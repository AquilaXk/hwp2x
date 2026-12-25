use crate::document_core::query_opt::DocumentIndexV4;
use crate::document_core::query_opt::corpus::{CorpusIndex, CorpusSearchRequest};
use crate::document_core::query_opt::ext::execute_hql;
use crate::document_core::query_optimizer::StyleFilter;
use crate::document_core::rag::{ChunkOptions, LinearizeFormat, chunk_document_to_jsonl};
use crate::document_core::scripting::{VmLimits, run_script_with_limits};
use crate::document_core::{
    ConflictPolicy, DocumentCore, EditCommand, QueryExpr, QueryOptions, QueryPlanner,
    SUPPORTED_HWPCTL_ACTIONS, SanitizeOptions, ThreatSeverity, compare_png_bytes, diff_documents,
    export_doclang, export_doclang_xml, export_otsl_tables, merge_documents_with_policy,
    parse_doclang, parse_doclang_with_vars, run_linear_scan,
};
use crate::dx::template::{TemplateContext, TemplateEngine, TemplateOptions};
use crate::error::{DiagnosticContext, Hwp2xError, Hwp2xResultExt};
use crate::interop::{self, EpubOptions, LatexOptions};
use crate::mcp::{McpServer, parse_conflict_policy, parse_validation_profile, save_core_to_path};
use crate::model::Document;
use crate::model::diff_patch::{
    UnifiedDiffOptions, diff_documents as diff_ast_documents, encode_h2mp,
    format_document_unified_diff,
};
use crate::paint::{PAINT_IR_SCHEMA_VERSION, PAINT_IR_V2_SCHEMA_VERSION, PageLayerTree};
use crate::parser;
use crate::parser::forensics_pro::{ForensicsConfig, ParserForensicsEngine};
use crate::pdf_import::{ImportProfile, PdfImportOptions, PdfResourceProfile, import_pdf_bytes};
use crate::renderer::html_export::epub_pro::{WebPublishConfig, WebPublishMode, WebPublisherPro};
use crate::renderer::html_export::{
    FixedHtmlOptions, SemanticHtmlOptions, render_document_to_fixed_html,
    render_document_to_semantic_html,
};
use crate::renderer::png_pro::PngEncodeOptions;
use crate::renderer::visual_diff_pro::{
    DiagnosticImageKind, VisualDiffConfig, VisualDiffProEngine,
};
use crate::renderer::{pdf, png, svg};
use crate::serializer;
use crate::serializer::archive_pro::cfb_defrag::{CfbDefragOptions, defragment_cfb_with_options};
use crate::validator::pro::{AutoFixOptions, auto_fix_document};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "hwp2x",
    version,
    about = "Pure-Rust HWP 5.0 / HWP 3.x / HWPX / HML / PDF document engine, layout/pagination engine, SVG/PNG/PDF renderer, visual diff tool, validator, CLI, and MCP server"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Machine-readable self-description of CLI, formats, Paint IR, hwpctl, and MCP capabilities.
    Capabilities,
    /// Show file metadata (format, version, sections, paragraphs, tables, fonts, page dimensions).
    Info { file: PathBuf },
    /// Fast structural & validation summary JSON (counts, BinData, fonts, unsupported elements, validation).
    Inspect { file: PathBuf },
    /// Validate document formatting & structural integrity (DVC-compatible profiles).
    Validate {
        file: PathBuf,
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Dump unified Document IR JSON (optionally filtered by section and paragraph).
    Dump {
        file: PathBuf,
        #[arg(short = 's', long)]
        section: Option<usize>,
        #[arg(short = 'p', long)]
        paragraph: Option<usize>,
    },
    /// Dump paginated layout items with coordinates and heights.
    DumpPages {
        file: PathBuf,
        #[arg(short = 'p', long)]
        page: Option<usize>,
    },
    /// Search text across paragraphs and table cells.
    Search { file: PathBuf, query: String },
    /// Run structured cost-based indexed queries with optional EXPLAIN plan and BM25 ranking.
    Query {
        file: PathBuf,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        field: Option<String>,
        #[arg(short = 's', long)]
        section: Option<usize>,
        #[arg(long)]
        in_table: bool,
        #[arg(long)]
        has_equation: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        sort_by_score: bool,
        #[arg(long)]
        explain: bool,
    },
    /// Compute a structural diff across metadata, paragraphs, table cells, and fields of two documents.
    Diff { file_a: PathBuf, file_b: PathBuf },
    /// Pixel-level visual diff between two PNG renders (MAE, RMSE, PSNR, 8x8 SSIM, optional diff PNG).
    RenderDiff {
        img_a: PathBuf,
        img_b: PathBuf,
        #[arg(long, default_value_t = 2.0)]
        threshold: f64,
        #[arg(long)]
        diff_out: Option<PathBuf>,
    },
    /// Benchmark parse, cold vs cached layout, linear vs indexed query, and SVG/PNG/PDF export timings.
    Bench {
        file: PathBuf,
        #[arg(short = 'n', long, default_value_t = 5)]
        iterations: usize,
    },
    /// Redact matching text across paragraphs, tables, fields, and metadata, then save.
    Redact {
        file: PathBuf,
        #[arg(long)]
        pattern: String,
        #[arg(long, default_value = "[REDACTED]")]
        replacement: String,
        #[arg(short = 'o', long)]
        output: PathBuf,
    },
    /// Strip identifying summary metadata (and optional fields/headers-footers) and save a clean document.
    Sanitize {
        file: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        clear_fields: bool,
        #[arg(long)]
        strip_headers_footers: bool,
    },
    /// Parallel black-box batch corpus test runner (parse, paginate, optional page-0 SVG render, zero-panic JSON report).
    CorpusTest {
        dir: PathBuf,
        #[arg(long)]
        render_svg: bool,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Export document to Markdown.
    ToMarkdown { file: PathBuf },
    /// Export document to semantic HTML.
    ToHtml {
        file: PathBuf,
        #[arg(long)]
        no_css: bool,
    },
    /// Export document pages to layered SVG files (multi-core parallel for multi-page documents).
    ExportSvg {
        file: PathBuf,
        #[arg(short = 'o', long, default_value = "output")]
        output: PathBuf,
        #[arg(short = 'p', long)]
        page: Option<usize>,
        #[arg(long)]
        debug_overlay: bool,
        #[arg(long)]
        text_as_paths: bool,
    },
    /// Export document pages to anti-aliased PNG images (multi-core parallel software rasterizer).
    ExportPng {
        file: PathBuf,
        #[arg(short = 'o', long, default_value = "output")]
        output: PathBuf,
        #[arg(short = 'p', long)]
        page: Option<usize>,
        #[arg(long, default_value_t = 150.0)]
        dpi: f32,
    },
    /// Export document to deterministic, byte-reproducible PDF 1.4.
    ExportPdf {
        file: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        text_as_paths: bool,
    },
    /// Import a PDF (1.4-1.7) into an editable or fidelity HWP 5.0 / HWPX / HML document.
    ImportPdf {
        input: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long, default_value = "editable")]
        profile: String,
        #[arg(long)]
        max_pages: Option<usize>,
    },
    /// Convert between HWP 5.0, HWPX, HML, HWP 3.x, HTML5, Markdown, and doclang formats.
    Convert {
        input: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        allow_lossy: bool,
    },
    /// Compile .dl doclang -> HWP/HWPX/HML, export document -> .dl (--export), or export OTSL tables (--otsl).
    Doclang {
        input: PathBuf,
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
        #[arg(long)]
        export: bool,
        #[arg(long)]
        otsl: bool,
        #[arg(long)]
        xml: bool,
        #[arg(long)]
        vars: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Export standalone fixed-layout or accessible semantic HTML5 (--mode fixed|semantic).
    ExportHtml {
        file: PathBuf,
        #[arg(long, default_value = "semantic")]
        mode: String,
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
        #[arg(long)]
        no_css: bool,
        #[arg(long)]
        no_toc: bool,
    },
    /// Export document to GFM Markdown.
    ExportMd {
        file: PathBuf,
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
    },
    /// Deterministic 3-way structural document merge (--base, --ours, --theirs, --output, --policy).
    Merge {
        #[arg(long)]
        base: PathBuf,
        #[arg(long)]
        ours: PathBuf,
        #[arg(long)]
        theirs: PathBuf,
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "mark")]
        policy: String,
    },
    /// Scan for hidden text, prompt injection, BiDi trojans, PII leaks, dangerous URIs, and scripts/OLE.
    ScanThreats {
        file: PathBuf,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        fail_on_high: bool,
    },
    /// Query Optimizer v3 with trigram prefilter, bounded regex, style bitmaps, BM25 ranking, and EXPLAIN plans.
    ExplainQuery {
        file: PathBuf,
        #[arg(long)]
        regex: Option<String>,
        #[arg(long)]
        contains: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        bold: Option<bool>,
        #[arg(long)]
        font: Option<String>,
        #[arg(short = 's', long)]
        section: Option<usize>,
        #[arg(long)]
        in_table: bool,
        #[arg(long)]
        bm25: bool,
        #[arg(long)]
        explain: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Fill named fields from a JSON object, recalculate table formulas, and save.
    FillFields {
        input: PathBuf,
        #[arg(long)]
        data: String,
        #[arg(short = 'o', long)]
        output: PathBuf,
    },
    /// Generate a rich sample document (.hwp / .hwpx / .hml) for immediate testing.
    InitSample {
        #[arg(short = 'o', long)]
        output: PathBuf,
    },
    /// Execute a declarative HQL (HWP Query Language) query against a document with optional EXPLAIN plan.
    Hql {
        file: PathBuf,
        query: String,
        #[arg(long)]
        explain: bool,
        #[arg(long)]
        json: bool,
    },
    /// Extract AI/RAG layout-aware hierarchical chunks as deterministic JSONL.
    Rag {
        file: PathBuf,
        #[arg(long, default_value_t = 512)]
        max_tokens: usize,
        #[arg(long, default_value = "markdown")]
        table_format: String,
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
    },
    /// Fill an HWP/HWPX/HML template with a JSON data file via the split-run-safe TemplateEngine.
    Template {
        template: PathBuf,
        data: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        strict: bool,
    },
    /// Run automated structural/accessibility/style auto-fixes and save the repaired document.
    AutoFix {
        file: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        no_compact_styles: bool,
    },
    /// Run deep binary forensics, polyglot, compression-bomb, DRM, and privacy leak audit.
    Forensics {
        file: PathBuf,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        fail_on_high: bool,
    },
    /// Publish a document to a spec-compliant W3C EPUB 3.3 OCF package with MathML & ARIA.
    Epub {
        file: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        fixed: bool,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        author: Option<String>,
    },
    /// Perceptual visual diff (SSIM, MS-SSIM, GMSD, CIEDE2000, YIQ) with optional Turbo heatmap PNG.
    DiffVisual {
        img_a: PathBuf,
        img_b: PathBuf,
        #[arg(long)]
        heatmap: Option<PathBuf>,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        json: bool,
    },
    /// Scrub forensic CFB slack space and compact/defragment an HWP 5.0 OLE2 container.
    Defrag {
        file: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long, default_value_t = 4096)]
        mini_cutoff: u32,
    },
    /// Compute structural AST diff (Patience + Myers), unified diff, and optional binary H2MP patch.
    DiffAst {
        file_a: PathBuf,
        file_b: PathBuf,
        #[arg(long)]
        h2mp_out: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Execute a sandboxed HwpScript program against a document with hard fuel limits.
    Script {
        file: PathBuf,
        script_src: String,
        #[arg(long, default_value_t = 1_000_000)]
        fuel: u64,
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
        #[arg(long)]
        from_file: bool,
    },
    /// Index a directory of HWP/HWPX/HML documents and execute BM25F/WAND or federated HQL search.
    CorpusSearch {
        dir: PathBuf,
        query: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        hql: bool,
        #[arg(long)]
        explain: bool,
    },
    /// Export a document via cross-office interop codecs (docx, odt, rtf, latex, epub).
    InteropExport {
        file: PathBuf,
        #[arg(long)]
        format: String,
        #[arg(short = 'o', long)]
        output: PathBuf,
    },
    /// Start built-in Model Context Protocol (MCP) JSON-RPC 2.0 stdio server.
    McpServe,
}

pub(crate) fn run_cli() -> ! {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("{}", err.format_diagnostic());
            std::process::exit(err.exit_code());
        }
    }
}

fn parse_with_context(path: &Path) -> crate::Result<Document> {
    parser::parse_file(path)
        .with_diagnostic(DiagnosticContext::new().with_file(path.display().to_string()))
}

fn run() -> crate::Result<i32> {
    let cli = Cli::parse();
    execute_command(cli.command)
}

#[cfg(test)]
fn run_from_args<I, T>(args: I) -> crate::Result<i32>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = Cli::try_parse_from(args).map_err(|e| Hwp2xError::Command(e.to_string()))?;
    execute_command(cli.command)
}

fn execute_command(command: Commands) -> crate::Result<i32> {
    match command {
        Commands::Capabilities => {
            let mcp_tools = McpServer::tool_definitions();
            let mcp_tools_count = mcp_tools.as_array().map_or(0, Vec::len);
            let caps = json!({
                "name": "hwp2x",
                "version": env!("CARGO_PKG_VERSION"),
                "pureRust": true,
                "formats": {
                    "read": ["hwp5", "hwp5-distribution", "hwp3", "hwpx", "hml", "pdf", "doclang"],
                    "write": [
                        "hwp5", "hwp5-distribution", "hwp3", "hwpx", "hml", "html-fixed",
                        "html-semantic", "epub3", "docx", "odt", "rtf", "latex", "markdown",
                        "doclang", "otsl"
                    ]
                },
                "paintIr": {
                    "schemaVersion": PAINT_IR_SCHEMA_VERSION,
                    "v2SchemaVersion": PAINT_IR_V2_SCHEMA_VERSION,
                    "textIrV2": true,
                    "planes": ["background", "behindText", "body", "inFrontOfText"],
                    "v2Backends": ["svg", "png-tiny-skia", "pdf-1.7", "html-fixed", "html-semantic", "canvas2d"]
                },
                "renderBackends": [
                    "svg", "png", "pdf", "html-fixed", "html-semantic", "epub3",
                    "pageLayerTreeJson", "paintIrV2", "canvas2d"
                ],
                "hwpctlActionsCount": SUPPORTED_HWPCTL_ACTIONS.len(),
                "formulaFunctionsCount": 64,
                "validationProfiles": ["structural", "public-official", "accessibility", "comprehensive"],
                "mcpToolsCount": mcp_tools_count,
                "exitCodes": {
                    "0": "ok",
                    "1": "io_or_runtime",
                    "2": "validation_or_diff_threshold_failed",
                    "3": "unsupported_or_encrypted",
                    "4": "invalid_format"
                },
                "cliCommands": [
                    "capabilities", "info", "inspect", "validate", "dump", "dump-pages", "search",
                    "query", "explain-query", "hql", "rag", "template", "auto-fix", "forensics",
                    "epub", "diff", "diff-ast", "render-diff", "diff-visual", "defrag", "merge",
                    "scan-threats", "script", "corpus-search", "interop-export", "bench", "redact",
                    "sanitize", "corpus-test", "doclang", "export-html", "export-md",
                    "to-markdown", "to-html", "export-svg", "export-png", "export-pdf",
                    "import-pdf", "convert", "fill-fields", "init-sample", "mcp-serve"
                ],
                "mcpTools": mcp_tools
            });
            println!("{}", serde_json::to_string_pretty(&caps)?);
        }
        Commands::Info { file } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            println!("{}", serde_json::to_string_pretty(&core.info())?);
        }
        Commands::Inspect { file } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            println!("{}", serde_json::to_string_pretty(&core.inspect())?);
        }
        Commands::Validate { file, profile } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            let prof = parse_validation_profile(&profile);
            let report = core.validate(&prof);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.valid {
                return Ok(2);
            }
        }
        Commands::Dump {
            file,
            section,
            paragraph,
        } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            println!("{}", core.dump_ir(section, paragraph)?);
        }
        Commands::DumpPages { file, page } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            let pages = core.layout_pages();
            let summary: Vec<Value> = pages
                .iter()
                .filter(|p| page.map(|idx| idx == p.page_index).unwrap_or(true))
                .map(|p| {
                    json!({
                        "pageIndex": p.page_index,
                        "widthPx": p.width_px,
                        "heightPx": p.height_px,
                        "items": p.items
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        Commands::Search { file, query } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            let hits = core.search(&query);
            println!("{}", serde_json::to_string_pretty(&hits)?);
        }
        Commands::Query {
            file,
            text,
            token,
            field,
            section,
            in_table,
            has_equation,
            limit,
            offset,
            sort_by_score,
            explain,
        } => {
            let mut predicates = Vec::new();
            if let Some(q) = text {
                predicates.push(QueryExpr::TextContains(q));
            }
            if let Some(tok) = token {
                predicates.push(QueryExpr::ExactToken(tok));
            }
            if let Some(spec) = field {
                let (name, value) = spec.split_once('=').ok_or_else(|| {
                    Hwp2xError::Command(format!("Invalid --field format: '{spec}'")).with_context(
                        DiagnosticContext::new()
                            .with_file(file.display().to_string())
                            .with_hint("Pass --field as `name=value` (e.g., --field 성명=홍길동)."),
                    )
                })?;
                predicates.push(QueryExpr::FieldEquals {
                    name: name.to_string(),
                    value: value.to_string(),
                });
            }
            if let Some(sec) = section {
                predicates.push(QueryExpr::InSection(sec));
            }
            if in_table {
                predicates.push(QueryExpr::InTable);
            }
            if has_equation {
                predicates.push(QueryExpr::HasEquation);
            }
            if predicates.is_empty() {
                return Err(Hwp2xError::Command(
                    "No query predicate supplied".to_string(),
                )
                .with_context(
                    DiagnosticContext::new()
                        .with_file(file.display().to_string())
                        .with_hint(
                            "Provide at least one filter: --text, --token, --field, --section, --in-table, or --has-equation.",
                        ),
                ));
            }
            let expr = if predicates.len() == 1 {
                predicates.remove(0)
            } else {
                QueryExpr::And(predicates)
            };

            let opts = QueryOptions {
                limit,
                offset,
                sort_by_score,
            };
            let core = DocumentCore::new(parse_with_context(&file)?);
            let result = core.run_query_with_options(&expr, &opts);
            if explain {
                let payload = json!({
                    "elapsedUs": result.elapsed_us,
                    "hitCount": result.hits.len(),
                    "explain": result.plan.explain(),
                    "plan": result.plan,
                    "hits": result.hits,
                    "scoredHits": result.scored_hits
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                let payload = json!({
                    "elapsedUs": result.elapsed_us,
                    "hitCount": result.hits.len(),
                    "hits": result.hits,
                    "scoredHits": result.scored_hits
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            }
        }
        Commands::Diff { file_a, file_b } => {
            let doc_a = parse_with_context(&file_a)?;
            let doc_b = parse_with_context(&file_b)?;
            let diff = diff_documents(&doc_a, &doc_b);
            println!("{}", serde_json::to_string_pretty(&diff)?);
        }
        Commands::RenderDiff {
            img_a,
            img_b,
            threshold,
            diff_out,
        } => {
            let bytes_a = std::fs::read(&img_a).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(img_a.display().to_string()))
            })?;
            let bytes_b = std::fs::read(&img_b).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(img_b.display().to_string()))
            })?;
            let mut diff_png_buf = Vec::new();
            let report = compare_png_bytes(
                &bytes_a,
                &bytes_b,
                if diff_out.is_some() {
                    Some(&mut diff_png_buf)
                } else {
                    None
                },
            )?;
            if let Some(ref out_path) = diff_out {
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(out_path, &diff_png_buf)?;
            }
            let passed = report.mismatch_percent <= threshold;
            let payload = json!({
                "imgA": img_a.display().to_string(),
                "imgB": img_b.display().to_string(),
                "threshold": threshold,
                "passed": passed,
                "diffOut": diff_out.as_ref().map(|p| p.display().to_string()),
                "report": report
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            if !passed {
                return Ok(2);
            }
        }
        Commands::Bench { file, iterations } => {
            let iters = iterations.max(1);
            let raw_bytes = std::fs::read(&file).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(file.display().to_string()))
            })?;

            // 1. Parse benchmark
            let t0 = Instant::now();
            let mut last_doc = None;
            for _ in 0..iters {
                last_doc = Some(parser::parse_bytes(&raw_bytes).with_diagnostic(
                    DiagnosticContext::new().with_file(file.display().to_string()),
                )?);
            }
            let parse_us = t0.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);
            let Some(doc) = last_doc else {
                return Err(Hwp2xError::Command(
                    "Bench requires at least one parse iteration".to_string(),
                ));
            };

            // 2. Cold vs cached layout benchmark
            // Warm up process-global font discovery once so `Layout (Cold)` measures
            // deterministic document layout rather than one-time OS font-directory scanning.
            {
                let warmup = DocumentCore::new(doc.clone());
                let _ = warmup.layout_pages_shared();
                let _ = warmup.build_page_layer_tree_shared(0);
            }
            let t_cold = Instant::now();
            let mut page_count = 0usize;
            for _ in 0..iters {
                let fresh = DocumentCore::new(doc.clone());
                page_count = fresh.layout_pages_shared().len();
                let _ = fresh.build_page_layer_tree_shared(0);
            }
            let layout_cold_us = t_cold.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);

            let cached_core = DocumentCore::new(doc.clone());
            let _ = cached_core.layout_pages_shared();
            let _ = cached_core.build_page_layer_tree_shared(0);
            let t_warm = Instant::now();
            for _ in 0..iters {
                let _ = cached_core.layout_pages_shared();
                let _ = cached_core.build_page_layer_tree_shared(0);
            }
            let layout_cached_us = t_warm.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);
            let layout_speedup = if layout_cached_us > 0.0 {
                layout_cold_us / layout_cached_us
            } else {
                0.0
            };

            // 3. Cold linear vs indexed query benchmark
            let probe_term = pick_benchmark_term(&doc);
            let query_expr = QueryExpr::And(vec![
                QueryExpr::InSection(0),
                QueryExpr::TextContains(probe_term.clone()),
            ]);

            let t_lin = Instant::now();
            let mut lin_hits = 0usize;
            for _ in 0..iters {
                lin_hits = run_linear_scan(&doc, &query_expr).len();
            }
            let query_linear_us = t_lin.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);

            let t_idx_build = Instant::now();
            let _ = cached_core.document_index();
            let index_build_us = t_idx_build.elapsed().as_secs_f64() * 1_000_000.0;

            let t_idx_q = Instant::now();
            let mut idx_hits = 0usize;
            for _ in 0..iters {
                idx_hits = cached_core.run_query(&query_expr).hits.len();
            }
            let query_indexed_us = t_idx_q.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);
            let query_speedup = if query_indexed_us > 0.0 {
                query_linear_us / query_indexed_us
            } else {
                0.0
            };

            // 4. Export benchmarks (SVG, PNG, PDF)
            let tree0 = cached_core
                .build_page_layer_tree_shared(0)
                .ok_or_else(|| Hwp2xError::InvalidIndex("Document has 0 pages".to_string()))?;
            let all_trees: Vec<_> = (0..page_count)
                .filter_map(|i| cached_core.build_page_layer_tree(i))
                .collect();

            let t_svg = Instant::now();
            let mut svg_bytes = 0usize;
            for _ in 0..iters {
                svg_bytes = svg::render_page_svg(&tree0, false).len();
            }
            let svg_us = t_svg.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);

            let t_png = Instant::now();
            let mut png_bytes = 0usize;
            for _ in 0..iters {
                png_bytes = png::render_page_png(&tree0, 96.0)?.len();
            }
            let png_us = t_png.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);

            let t_pdf = Instant::now();
            let mut pdf_bytes = 0usize;
            for _ in 0..iters {
                pdf_bytes = pdf::render_pdf_bytes_with_options(&all_trees, false).len();
            }
            let pdf_us = t_pdf.elapsed().as_secs_f64() * 1_000_000.0 / (iters as f64);

            let report = json!({
                "file": file.display().to_string(),
                "fileBytes": raw_bytes.len(),
                "iterations": iters,
                "pages": page_count,
                "parse": {
                    "avgUs": round2(parse_us),
                    "avgMs": round3(parse_us / 1000.0)
                },
                "layout": {
                    "coldAvgUs": round2(layout_cold_us),
                    "coldAvgMs": round3(layout_cold_us / 1000.0),
                    "cachedAvgUs": round2(layout_cached_us),
                    "cachedAvgMs": round3(layout_cached_us / 1000.0),
                    "speedup": round2(layout_speedup),
                    "cacheStats": cached_core.layout_cache_stats()
                },
                "query": {
                    "probeTerm": probe_term,
                    "hits": idx_hits,
                    "linearMatchesIndexed": lin_hits == idx_hits,
                    "indexBuildUs": round2(index_build_us),
                    "linearAvgUs": round2(query_linear_us),
                    "indexedAvgUs": round2(query_indexed_us),
                    "speedup": round2(query_speedup)
                },
                "export": {
                    "svg": {
                        "avgUs": round2(svg_us),
                        "avgMs": round3(svg_us / 1000.0),
                        "bytes": svg_bytes
                    },
                    "png96dpi": {
                        "avgUs": round2(png_us),
                        "avgMs": round3(png_us / 1000.0),
                        "bytes": png_bytes
                    },
                    "pdf": {
                        "avgUs": round2(pdf_us),
                        "avgMs": round3(pdf_us / 1000.0),
                        "bytes": pdf_bytes
                    }
                }
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::ToMarkdown { file } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            print!("{}", core.to_markdown());
        }
        Commands::ToHtml { file, no_css } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            print!("{}", core.to_html(!no_css));
        }
        Commands::ExportSvg {
            file,
            output,
            page,
            debug_overlay,
            text_as_paths,
        } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            std::fs::create_dir_all(&output)?;
            let total = core.page_count();
            let indices: Vec<usize> = match page {
                Some(idx) => vec![idx],
                None => (0..total).collect(),
            };
            let page_trees: Vec<(usize, Arc<PageLayerTree>)> = indices
                .into_iter()
                .filter_map(|idx| core.build_page_layer_tree_shared(idx).map(|t| (idx, t)))
                .collect();
            let written = export_pages_parallel(&page_trees, |idx, tree| {
                let svg_str = svg::render_page_svg_with_options(tree, debug_overlay, text_as_paths);
                let out_path = output.join(format!("page_{:03}.svg", idx + 1));
                std::fs::write(&out_path, svg_str)?;
                Ok(out_path)
            })?;
            for (_, out_path) in written {
                println!("Wrote {}", out_path.display());
            }
        }
        Commands::ExportPng {
            file,
            output,
            page,
            dpi,
        } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            std::fs::create_dir_all(&output)?;
            let total = core.page_count();
            let indices: Vec<usize> = match page {
                Some(idx) => vec![idx],
                None => (0..total).collect(),
            };
            let page_trees: Vec<(usize, Arc<PageLayerTree>)> = indices
                .into_iter()
                .filter_map(|idx| core.build_page_layer_tree_shared(idx).map(|t| (idx, t)))
                .collect();
            let written = export_pages_parallel(&page_trees, |idx, tree| {
                let png_bytes = png::render_page_png(tree, dpi)?;
                let out_path = output.join(format!("page_{:03}.png", idx + 1));
                std::fs::write(&out_path, png_bytes)?;
                Ok(out_path)
            })?;
            for (_, out_path) in written {
                println!("Wrote {}", out_path.display());
            }
        }
        Commands::ExportPdf {
            file,
            output,
            text_as_paths,
        } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            let total = core.page_count();
            let trees: Vec<_> = (0..total)
                .filter_map(|i| core.build_page_layer_tree(i))
                .collect();
            let bytes = pdf::render_pdf_bytes_with_options(&trees, text_as_paths);
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, bytes)?;
            println!("Wrote {} ({} pages)", output.display(), trees.len());
        }
        Commands::ImportPdf {
            input,
            output,
            profile,
            max_pages,
        } => {
            let import_profile = match profile.to_ascii_lowercase().as_str() {
                "editable" => ImportProfile::Editable,
                "fidelity" => ImportProfile::Fidelity,
                other => {
                    return Err(Hwp2xError::Command(format!(
                        "Unsupported PDF import profile: '{other}'"
                    ))
                    .with_context(
                        DiagnosticContext::new()
                            .with_file(input.display().to_string())
                            .with_hint("Use `--profile editable` or `--profile fidelity`."),
                    ));
                }
            };
            let mut resources = PdfResourceProfile::default();
            if let Some(mp) = max_pages {
                resources.max_pages = mp.max(1);
            }
            let opts = PdfImportOptions {
                profile: import_profile,
                password: None,
                resources,
            };
            let raw_pdf = std::fs::read(&input).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(input.display().to_string()))
            })?;
            let imported = import_pdf_bytes(&raw_pdf, &opts)
                .with_diagnostic(DiagnosticContext::new().with_file(input.display().to_string()))?;
            let core = DocumentCore::new(imported.document);
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            save_core_to_path(&core, &output.to_string_lossy())?;
            let payload = json!({
                "input": input.display().to_string(),
                "output": output.display().to_string(),
                "profile": profile.to_ascii_lowercase(),
                "stats": imported.stats,
                "info": core.info()
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::Convert {
            input,
            output,
            to,
            allow_lossy,
        } => {
            let doc = if matches!(
                input
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("dl" | "doclang")
            ) {
                let src = std::fs::read_to_string(&input).map_err(|e| {
                    Hwp2xError::Io(e).with_context(
                        DiagnosticContext::new().with_file(input.display().to_string()),
                    )
                })?;
                parse_doclang(&src).with_diagnostic(
                    DiagnosticContext::new().with_file(input.display().to_string()),
                )?
            } else {
                parse_with_context(&input)?
            };
            let core = DocumentCore::new(doc);
            let target = to
                .unwrap_or_else(|| {
                    output
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("hwp")
                        .to_string()
                })
                .to_lowercase();
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            match target.as_str() {
                "hwp" | "hwp5" => std::fs::write(&output, core.export_hwp5()?)?,
                "hwpx" => std::fs::write(&output, core.export_hwpx()?)?,
                "hml" => std::fs::write(&output, core.export_hml(allow_lossy)?)?,
                "hwp3" => std::fs::write(&output, serializer::serialize_hwp3(core.document())?)?,
                "html" | "htm" | "html-semantic" => {
                    let html = render_document_to_semantic_html(
                        core.document(),
                        &SemanticHtmlOptions::default(),
                    )?;
                    std::fs::write(&output, html)?;
                }
                "html-fixed" => {
                    let html = render_document_to_fixed_html(
                        core.document(),
                        &FixedHtmlOptions::default(),
                    );
                    std::fs::write(&output, html)?;
                }
                "md" | "markdown" => {
                    let md = serializer::serialize_markdown(core.document())?;
                    std::fs::write(&output, md)?;
                }
                "dl" | "doclang" => {
                    let dl = export_doclang(core.document());
                    std::fs::write(&output, dl)?;
                }
                other => {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Unsupported target format: {other}"
                    ))
                    .with_context(
                        DiagnosticContext::new()
                            .with_file(output.display().to_string())
                            .with_hint(
                                "Use one of: hwp, hwp5, hwp3, hwpx, hml, html, html-fixed, md, or dl.",
                            ),
                    ));
                }
            }
            println!("Converted {} -> {}", input.display(), output.display());
        }
        Commands::Doclang {
            input,
            output,
            export,
            otsl,
            xml,
            vars,
            json: as_json,
        } => {
            if otsl {
                let doc = parse_with_context(&input)?;
                let tables = export_otsl_tables(&doc);
                if let Some(ref out_path) = output {
                    if let Some(parent) = out_path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        std::fs::create_dir_all(parent)?;
                    }
                    let content = if as_json {
                        serde_json::to_string_pretty(&json!({
                            "tableCount": tables.len(),
                            "tables": tables
                        }))?
                    } else {
                        tables.join("\n\n")
                    };
                    std::fs::write(out_path, content)?;
                } else if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "tableCount": tables.len(),
                            "tables": tables
                        }))?
                    );
                } else {
                    for (idx, tbl) in tables.iter().enumerate() {
                        if idx > 0 {
                            println!();
                        }
                        println!("{tbl}");
                    }
                }
            } else if export || xml {
                let doc = parse_with_context(&input)?;
                if xml {
                    let (dl_xml, loss) = export_doclang_xml(&doc);
                    if let Some(ref out_path) = output {
                        if let Some(parent) = out_path.parent()
                            && !parent.as_os_str().is_empty()
                        {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(out_path, &dl_xml)?;
                    }
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "format": "doclang-xml",
                                "output": output.as_ref().map(|p| p.display().to_string()),
                                "xml": dl_xml,
                                "lossReport": loss
                            }))?
                        );
                    } else if output.is_none() {
                        print!("{dl_xml}");
                    } else if let Some(out_path) = output {
                        println!("Exported DocLang XML to {}", out_path.display());
                    }
                } else {
                    let dl = export_doclang(&doc);
                    if let Some(ref out_path) = output {
                        if let Some(parent) = out_path.parent()
                            && !parent.as_os_str().is_empty()
                        {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(out_path, &dl)?;
                    }
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "format": "doclang",
                                "output": output.as_ref().map(|p| p.display().to_string()),
                                "doclang": dl
                            }))?
                        );
                    } else if output.is_none() {
                        print!("{dl}");
                    } else if let Some(out_path) = output {
                        println!("Exported doclang to {}", out_path.display());
                    }
                }
            } else {
                let src = std::fs::read_to_string(&input).map_err(|e| {
                    Hwp2xError::Io(e).with_context(
                        DiagnosticContext::new().with_file(input.display().to_string()),
                    )
                })?;
                let doc = if let Some(vars_str) = vars {
                    let map_val: serde_json::Map<String, Value> = serde_json::from_str(&vars_str)?;
                    let mut map = BTreeMap::new();
                    for (k, v) in map_val {
                        let s = v
                            .as_str()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| v.to_string());
                        map.insert(k, s);
                    }
                    parse_doclang_with_vars(&src, &map)?
                } else {
                    parse_doclang(&src)?
                };
                let core = DocumentCore::new(doc);
                let out_path = output.ok_or_else(|| {
                    Hwp2xError::Command(
                        "Compiling doclang requires -o/--output <file.hwp|.hwpx|.hml>".to_string(),
                    )
                })?;
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                save_core_to_path(&core, &out_path.to_string_lossy())?;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "input": input.display().to_string(),
                            "output": out_path.display().to_string(),
                            "info": core.info()
                        }))?
                    );
                } else {
                    println!(
                        "Compiled doclang {} -> {}",
                        input.display(),
                        out_path.display()
                    );
                }
            }
        }
        Commands::ExportHtml {
            file,
            mode,
            output,
            no_css,
            no_toc,
        } => {
            let doc = parse_with_context(&file)?;
            let html = match mode.to_ascii_lowercase().as_str() {
                "fixed" => {
                    let opts = FixedHtmlOptions {
                        embed_styles: !no_css,
                        include_toc_sidebar: !no_toc,
                        ..FixedHtmlOptions::default()
                    };
                    render_document_to_fixed_html(&doc, &opts)
                }
                "semantic" => {
                    let opts = SemanticHtmlOptions {
                        embed_styles: !no_css,
                        include_toc: !no_toc,
                        ..SemanticHtmlOptions::default()
                    };
                    render_document_to_semantic_html(&doc, &opts)?
                }
                other => {
                    return Err(Hwp2xError::Command(format!(
                        "Unsupported HTML export mode '{other}'"
                    ))
                    .with_context(
                        DiagnosticContext::new()
                            .with_file(file.display().to_string())
                            .with_hint("Use `--mode fixed` or `--mode semantic`."),
                    ));
                }
            };
            if let Some(out_path) = output {
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&out_path, &html)?;
                println!("Wrote {} ({} bytes)", out_path.display(), html.len());
            } else {
                print!("{html}");
            }
        }
        Commands::ExportMd { file, output } => {
            let doc = parse_with_context(&file)?;
            let md = serializer::serialize_markdown(&doc)?;
            if let Some(out_path) = output {
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&out_path, &md)?;
                println!("Wrote {} ({} bytes)", out_path.display(), md.len());
            } else {
                print!("{md}");
            }
        }
        Commands::Merge {
            base,
            ours,
            theirs,
            output,
            policy,
        } => {
            let merge_policy = parse_conflict_policy(&policy).map_err(Hwp2xError::Command)?;
            let base_doc = parse_with_context(&base)?;
            let ours_doc = parse_with_context(&ours)?;
            let theirs_doc = parse_with_context(&theirs)?;
            let result =
                merge_documents_with_policy(&base_doc, &ours_doc, &theirs_doc, merge_policy);
            let blocked_by_fail =
                merge_policy == ConflictPolicy::FailOnConflict && result.has_conflicts;
            if let Some(ref out_path) = output
                && !blocked_by_fail
            {
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                let merged_core = DocumentCore::new(result.merged.clone());
                save_core_to_path(&merged_core, &out_path.to_string_lossy())?;
            }
            let payload = json!({
                "base": base.display().to_string(),
                "ours": ours.display().to_string(),
                "theirs": theirs.display().to_string(),
                "policy": policy,
                "output": output.as_ref().map(|p| p.display().to_string()),
                "hasConflicts": result.has_conflicts,
                "autoMergedChanges": result.auto_merged_changes,
                "conflictCount": result.conflicts.len(),
                "conflicts": result.conflicts
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            if blocked_by_fail {
                return Ok(2);
            }
        }
        Commands::ScanThreats {
            file,
            json: as_json,
            fail_on_high,
        } => {
            let core = DocumentCore::new(parse_with_context(&file)?);
            let report = core.scan_threats();
            let has_high = report
                .findings
                .iter()
                .any(|f| matches!(f.severity, ThreatSeverity::High | ThreatSeverity::Critical));
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Risk score: {} | Threats: {} | PII matches: {}",
                    report.risk_score,
                    report.threat_count,
                    report.pii_matches.len()
                );
                println!("{}", report.summary);
                for f in &report.findings {
                    println!(
                        "  [{:?}/{:?}] {}: {}",
                        f.severity, f.category, f.location, f.description
                    );
                }
            }
            if fail_on_high && has_high {
                return Ok(2);
            }
        }
        Commands::ExplainQuery {
            file,
            regex,
            contains,
            token,
            bold,
            font,
            section,
            in_table,
            bm25,
            explain,
            json: as_json,
            limit,
            offset,
        } => {
            let mut predicates = Vec::new();
            if let Some(c) = contains {
                predicates.push(QueryExpr::TextContains(c));
            }
            if let Some(tok) = token {
                predicates.push(QueryExpr::ExactToken(tok));
            }
            if let Some(re) = regex {
                predicates.push(QueryExpr::RegexMatch(re));
            }
            if bold.is_some() || font.is_some() {
                predicates.push(QueryExpr::StyleMatches(StyleFilter {
                    bold,
                    font_name: font,
                    ..StyleFilter::default()
                }));
            }
            if let Some(sec) = section {
                predicates.push(QueryExpr::InSection(sec));
            }
            if in_table {
                predicates.push(QueryExpr::InTable);
            }
            if predicates.is_empty() {
                return Err(Hwp2xError::Command(
                    "No query predicate supplied".to_string(),
                )
                .with_context(
                    DiagnosticContext::new()
                        .with_file(file.display().to_string())
                        .with_hint(
                            "Provide at least one filter: --contains, --regex, --token, --bold, --font, --section, or --in-table.",
                        ),
                ));
            }
            let expr = if predicates.len() == 1 {
                predicates.remove(0)
            } else {
                QueryExpr::And(predicates)
            };
            let core = DocumentCore::new(parse_with_context(&file)?);
            let idx = core.document_index();
            let explain_plan = QueryPlanner::new(&idx).explain(&expr);
            let opts = QueryOptions {
                limit,
                offset,
                sort_by_score: bm25,
            };
            let result = core.run_query_with_options(&expr, &opts);
            if as_json || !explain {
                let payload = json!({
                    "elapsedUs": result.elapsed_us,
                    "hitCount": result.hits.len(),
                    "bm25": bm25,
                    "explainText": explain_plan.to_text(),
                    "explainPlan": explain_plan,
                    "hits": result.hits,
                    "scoredHits": result.scored_hits
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!("{}", explain_plan.to_text());
                println!(
                    "Hits: {} (elapsed: {}us, bm25={})",
                    result.hits.len(),
                    result.elapsed_us,
                    bm25
                );
                for sh in &result.scored_hits {
                    println!(
                        "  [score={:.3}] {} -> {}",
                        sh.score, sh.hit.location, sh.hit.snippet
                    );
                }
            }
        }
        Commands::FillFields {
            input,
            data,
            output,
        } => {
            let mut core = DocumentCore::new(parse_with_context(&input)?);
            let map: serde_json::Map<String, Value> = serde_json::from_str(&data)?;
            for (k, v) in map {
                let val = v
                    .as_str()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| v.to_string());
                core.execute(EditCommand::PutFieldText { name: k, text: val })?;
            }
            core.execute(EditCommand::RecalculateTables)?;
            save_core_to_path(&core, &output.to_string_lossy())?;
            println!("Saved filled document to {}", output.display());
        }
        Commands::Redact {
            file,
            pattern,
            replacement,
            output,
        } => {
            let mut core = DocumentCore::new(parse_with_context(&file)?);
            let report = core.redact(&pattern, &replacement);
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            save_core_to_path(&core, &output.to_string_lossy())?;
            let payload = json!({
                "input": file.display().to_string(),
                "output": output.display().to_string(),
                "report": report
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::Sanitize {
            file,
            output,
            clear_fields,
            strip_headers_footers,
        } => {
            let mut core = DocumentCore::new(parse_with_context(&file)?);
            let opts = SanitizeOptions {
                strip_metadata: true,
                clear_fields,
                strip_headers_footers,
            };
            let report = core.sanitize(&opts);
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            save_core_to_path(&core, &output.to_string_lossy())?;
            let payload = json!({
                "input": file.display().to_string(),
                "output": output.display().to_string(),
                "report": report
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::CorpusTest {
            dir,
            render_svg,
            limit,
        } => {
            let run_start = Instant::now();
            let mut files = Vec::new();
            collect_corpus_files(&dir, &mut files).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(dir.display().to_string()))
            })?;
            files.sort();
            if let Some(max_n) = limit {
                files.truncate(max_n);
            }

            let total = files.len();
            let workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(total.max(1));

            let outcomes: Vec<(usize, CorpusFileOutcome)> = if workers <= 1 || total <= 1 {
                files
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (i, run_corpus_file(p, render_svg)))
                    .collect()
            } else {
                // Schedule largest files first (LPT) through a lock-free AtomicUsize work-stealing
                // index queue so heavy documents never stall tail worker threads.
                let mut schedule: Vec<(usize, u64)> = files
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let sz = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                        (i, sz)
                    })
                    .collect();
                schedule.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

                let next_idx = AtomicUsize::new(0);
                let files_ref = &files;
                let schedule_ref = &schedule;
                let next_ref = &next_idx;
                let per_worker: Vec<Vec<(usize, CorpusFileOutcome)>> = std::thread::scope(|s| {
                    let mut handles = Vec::with_capacity(workers);
                    for _ in 0..workers {
                        handles.push(s.spawn(move || {
                            let mut local = Vec::new();
                            loop {
                                let slot = next_ref.fetch_add(1, Ordering::Relaxed);
                                if slot >= schedule_ref.len() {
                                    break;
                                }
                                let file_idx = schedule_ref[slot].0;
                                local.push((
                                    file_idx,
                                    run_corpus_file(&files_ref[file_idx], render_svg),
                                ));
                            }
                            local
                        }));
                    }
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join().map_err(|_| {
                                Hwp2xError::Command(
                                    "Corpus worker panicked outside catch_unwind".to_string(),
                                )
                            })
                        })
                        .collect::<crate::Result<Vec<_>>>()
                })?;
                let mut flat: Vec<(usize, CorpusFileOutcome)> =
                    per_worker.into_iter().flatten().collect();
                // Deterministic ordering matching lexicographically sorted `files`
                flat.sort_by_key(|(idx, _)| *idx);
                flat
            };

            let mut parsed_ok = 0usize;
            let mut layout_ok = 0usize;
            let mut svg_ok = 0usize;
            let mut encrypted_skipped = 0usize;
            let mut failed = 0usize;
            let mut total_parse_ms = 0.0_f64;
            let mut format_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
            let mut error_entries: Vec<Value> = Vec::new();
            let mut error_buckets: BTreeMap<String, usize> = BTreeMap::new();

            for (_, outcome) in outcomes {
                match outcome {
                    CorpusFileOutcome::Ok {
                        fmt_key,
                        parse_ms,
                        svg_rendered,
                    } => {
                        parsed_ok += 1;
                        layout_ok += 1;
                        if svg_rendered {
                            svg_ok += 1;
                        }
                        total_parse_ms += parse_ms;
                        *format_counts.entry(fmt_key).or_insert(0) += 1;
                    }
                    CorpusFileOutcome::EncryptedSkipped => {
                        encrypted_skipped += 1;
                    }
                    CorpusFileOutcome::LayoutFailed {
                        fmt_key,
                        parse_ms,
                        file,
                        stage,
                        error,
                        bucket,
                    } => {
                        parsed_ok += 1;
                        total_parse_ms += parse_ms;
                        *format_counts.entry(fmt_key).or_insert(0) += 1;
                        failed += 1;
                        *error_buckets.entry(bucket).or_insert(0) += 1;
                        if error_entries.len() < 50 {
                            error_entries.push(json!({
                                "file": file,
                                "stage": stage,
                                "error": error
                            }));
                        }
                    }
                    CorpusFileOutcome::ParseFailed {
                        file,
                        stage,
                        error,
                        bucket,
                    } => {
                        failed += 1;
                        *error_buckets.entry(bucket).or_insert(0) += 1;
                        if error_entries.len() < 50 {
                            error_entries.push(json!({
                                "file": file,
                                "stage": stage,
                                "error": error
                            }));
                        }
                    }
                }
            }

            let avg_parse_ms = if parsed_ok > 0 {
                round3(total_parse_ms / (parsed_ok as f64))
            } else {
                0.0
            };
            let mut bucket_list: Vec<(String, usize)> = error_buckets.into_iter().collect();
            bucket_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let error_summary: Vec<Value> = bucket_list
                .into_iter()
                .take(20)
                .map(|(error, count)| json!({ "count": count, "error": error }))
                .collect();

            let report = json!({
                "directory": dir.display().to_string(),
                "render_svg": render_svg,
                "workers": workers,
                "total": total,
                "parsed_ok": parsed_ok,
                "layout_ok": layout_ok,
                "svg_ok": svg_ok,
                "encrypted_skipped": encrypted_skipped,
                "failed": failed,
                "avg_parse_ms": avg_parse_ms,
                "total_elapsed_ms": round2(run_start.elapsed().as_secs_f64() * 1000.0),
                "format_counts": format_counts,
                "error_summary": error_summary,
                "top_errors": error_entries
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::InitSample { output } => {
            let core = DocumentCore::new(Document::sample_demo());
            save_core_to_path(&core, &output.to_string_lossy())?;
            println!("Created sample document at {}", output.display());
        }
        Commands::Hql {
            file,
            query,
            explain,
            json: as_json,
        } => {
            let doc = parse_with_context(&file)?;
            let index = DocumentIndexV4::build(&doc, 0);
            let trimmed = query.trim();
            let effective_query = if explain && !trimmed.to_ascii_uppercase().starts_with("EXPLAIN")
            {
                format!("EXPLAIN ANALYZE {trimmed}")
            } else {
                trimmed.to_string()
            };
            let exec = execute_hql(&effective_query, &index).map_err(|e| {
                Hwp2xError::Command(e.format_pretty(&effective_query))
                    .with_context(DiagnosticContext::new().with_file(file.display().to_string()))
            })?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&exec)?);
            } else {
                if let Some(ref ea) = exec.explain_analyze {
                    println!("{}", ea.format_tree());
                } else if let Some(ref ep) = exec.explain {
                    println!("{}", ep.format_tree());
                }
                if let Some(ref res) = exec.result {
                    println!(
                        "Hits: {} (total_matched={}, elapsed_ns={})",
                        res.hits.len(),
                        res.total_matched,
                        res.elapsed_ns
                    );
                    if !res.scored_hits.is_empty() {
                        for sh in &res.scored_hits {
                            println!(
                                "  [score={:.3}] {} -> {}",
                                sh.score, sh.hit.location, sh.hit.snippet
                            );
                        }
                    } else {
                        for h in &res.hits {
                            println!("  {} -> {}", h.location, h.snippet);
                        }
                    }
                }
            }
        }
        Commands::Rag {
            file,
            max_tokens,
            table_format,
            output,
        } => {
            let doc = parse_with_context(&file)?;
            let fmt = parse_rag_table_format(&table_format)?;
            let opts = ChunkOptions {
                max_tokens: max_tokens.max(16),
                table_format: fmt,
                ..ChunkOptions::default()
            };
            let jsonl = chunk_document_to_jsonl(&doc, &opts);
            if let Some(out_path) = output {
                ensure_parent_dir(&out_path)?;
                std::fs::write(&out_path, &jsonl)?;
                println!("Wrote {} ({} bytes)", out_path.display(), jsonl.len());
            } else {
                print!("{jsonl}");
            }
        }
        Commands::Template {
            template,
            data,
            output,
            strict,
        } => {
            let mut doc = parse_with_context(&template)?;
            let json_str = std::fs::read_to_string(&data).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(data.display().to_string()))
            })?;
            let ctx = TemplateContext::from_json_str(&json_str)?;
            let opts = if strict {
                TemplateOptions::strict()
            } else {
                TemplateOptions::default()
            };
            let report = TemplateEngine::render_with_options(&mut doc, &ctx, &opts)?;
            ensure_parent_dir(&output)?;
            save_core_to_path(&DocumentCore::new(doc), &output.to_string_lossy())?;
            let payload = json!({
                "template": template.display().to_string(),
                "data": data.display().to_string(),
                "output": output.display().to_string(),
                "report": report
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::AutoFix {
            file,
            output,
            no_compact_styles,
        } => {
            let mut doc = parse_with_context(&file)?;
            let opts = AutoFixOptions {
                compact_styles: !no_compact_styles,
                ..AutoFixOptions::default()
            };
            let report = auto_fix_document(&mut doc, &opts);
            ensure_parent_dir(&output)?;
            save_core_to_path(&DocumentCore::new(doc), &output.to_string_lossy())?;
            let payload = json!({
                "input": file.display().to_string(),
                "output": output.display().to_string(),
                "totalFixes": report.total_fixes(),
                "report": report
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::Forensics {
            file,
            json: as_json,
            strict,
            fail_on_high,
        } => {
            let raw = std::fs::read(&file).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(file.display().to_string()))
            })?;
            let cfg = if strict {
                ForensicsConfig::strict()
            } else {
                ForensicsConfig::default()
            };
            let report = ParserForensicsEngine::new(cfg).analyze(&raw);
            if as_json {
                println!("{}", report.to_json_pretty()?);
            } else {
                print!("{}", report.to_markdown_summary());
            }
            if fail_on_high && report.has_critical_or_high() {
                return Ok(2);
            }
        }
        Commands::Epub {
            file,
            output,
            fixed,
            title,
            author,
        } => {
            let doc = parse_with_context(&file)?;
            let mode = if fixed {
                WebPublishMode::Epub3FixedLayout
            } else {
                WebPublishMode::Epub3Reflowable
            };
            let mut cfg = WebPublishConfig::for_mode(mode);
            if let Some(t) = title {
                cfg = cfg.with_title(t);
            }
            if let Some(a) = author {
                cfg = cfg.with_author(a);
            }
            let bundle = WebPublisherPro::new(cfg).publish(&doc)?;
            let epub_bytes = bundle.epub_bytes.ok_or_else(|| {
                Hwp2xError::InvalidFormat(
                    "EPUB 3.3 publisher did not produce a binary archive".to_string(),
                )
            })?;
            ensure_parent_dir(&output)?;
            std::fs::write(&output, &epub_bytes)?;
            let payload = json!({
                "input": file.display().to_string(),
                "output": output.display().to_string(),
                "mode": mode,
                "bytes": epub_bytes.len(),
                "stats": bundle.stats,
                "epubReport": bundle.epub_report,
                "warnings": bundle.warnings
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::DiffVisual {
            img_a,
            img_b,
            heatmap,
            strict,
            json: as_json,
        } => {
            let bytes_a = std::fs::read(&img_a).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(img_a.display().to_string()))
            })?;
            let bytes_b = std::fs::read(&img_b).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(img_b.display().to_string()))
            })?;
            let mut cfg = if strict {
                VisualDiffConfig::strict()
            } else {
                VisualDiffConfig::default()
            };
            if heatmap.is_some() {
                cfg = cfg.with_diagnostic_outputs(vec![DiagnosticImageKind::HeatmapOverlay]);
            }
            let engine = VisualDiffProEngine::new(cfg);
            let bundle = engine.compare_png_bytes(&bytes_a, &bytes_b)?;
            if let Some(ref hm_path) = heatmap
                && let Some(diag) = bundle.diagnostic(DiagnosticImageKind::HeatmapOverlay)
            {
                let (hm_png, _) = diag.encode_png(&PngEncodeOptions::default())?;
                ensure_parent_dir(hm_path)?;
                std::fs::write(hm_path, hm_png)?;
            }
            if as_json {
                println!("{}", bundle.report.to_json_pretty()?);
            } else {
                println!(
                    "{}\n\n{}",
                    bundle.report.summary_en(),
                    bundle.report.to_markdown_table()
                );
            }
            if !bundle.report.verdict.is_pass() {
                return Ok(2);
            }
        }
        Commands::Defrag {
            file,
            output,
            mini_cutoff,
        } => {
            let raw = std::fs::read(&file).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(file.display().to_string()))
            })?;
            let opts = CfbDefragOptions {
                mini_cutoff,
                ..CfbDefragOptions::default()
            };
            let defrag = defragment_cfb_with_options(&raw, &opts)?;
            ensure_parent_dir(&output)?;
            std::fs::write(&output, &defrag.bytes)?;
            let payload = json!({
                "input": file.display().to_string(),
                "output": output.display().to_string(),
                "report": defrag.report
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::DiffAst {
            file_a,
            file_b,
            h2mp_out,
            json: as_json,
        } => {
            let doc_a = parse_with_context(&file_a)?;
            let doc_b = parse_with_context(&file_b)?;
            let patch = diff_ast_documents(&doc_a, &doc_b);
            let mut h2mp_bytes = None;
            if let Some(ref out_path) = h2mp_out {
                let encoded =
                    encode_h2mp(&patch).map_err(|e| Hwp2xError::InvalidFormat(e.to_string()))?;
                h2mp_bytes = Some(encoded.len());
                ensure_parent_dir(out_path)?;
                std::fs::write(out_path, &encoded)?;
            }
            let unified =
                format_document_unified_diff(&doc_a, &doc_b, &UnifiedDiffOptions::default());
            if as_json {
                let payload = json!({
                    "fileA": file_a.display().to_string(),
                    "fileB": file_b.display().to_string(),
                    "h2mpOut": h2mp_out.as_ref().map(|p| p.display().to_string()),
                    "h2mpBytes": h2mp_bytes,
                    "opCount": patch.ops.len(),
                    "stats": patch.stats,
                    "unifiedDiff": unified,
                    "patch": patch
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                print!("{unified}");
            }
        }
        Commands::Script {
            file,
            script_src,
            fuel,
            output,
            from_file,
        } => {
            let mut core = DocumentCore::new(parse_with_context(&file)?);
            let source = if from_file {
                std::fs::read_to_string(&script_src).map_err(|e| {
                    Hwp2xError::Io(e)
                        .with_context(DiagnosticContext::new().with_file(script_src.clone()))
                })?
            } else {
                script_src
            };
            let limits = VmLimits {
                max_fuel: fuel,
                ..VmLimits::default()
            };
            let exec = run_script_with_limits(&source, &mut core, limits)
                .map_err(|e| Hwp2xError::Command(e.to_string()))?;
            if let Some(ref out_path) = output {
                ensure_parent_dir(out_path)?;
                save_core_to_path(&core, &out_path.to_string_lossy())?;
            }
            let payload = json!({
                "file": file.display().to_string(),
                "output": output.as_ref().map(|p| p.display().to_string()),
                "value": exec.value.to_json(),
                "display": exec.value.display_string(),
                "stdout": exec.output,
                "stats": exec.stats,
                "revision": core.revision()
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::CorpusSearch {
            dir,
            query,
            limit,
            hql,
            explain,
        } => {
            let mut files = Vec::new();
            collect_corpus_files(&dir, &mut files).map_err(|e| {
                Hwp2xError::Io(e)
                    .with_context(DiagnosticContext::new().with_file(dir.display().to_string()))
            })?;
            files.sort();
            let mut index = CorpusIndex::new();
            let mut indexed_files = 0usize;
            let mut skipped_files = 0usize;
            for p in &files {
                match parser::parse_file(p) {
                    Ok(doc) => {
                        index.add_model_document(p.display().to_string(), &doc);
                        indexed_files += 1;
                    }
                    Err(_) => {
                        skipped_files += 1;
                    }
                }
            }
            if hql || explain {
                let trimmed = query.trim();
                let effective = if explain && !trimmed.to_ascii_uppercase().starts_with("EXPLAIN") {
                    format!("EXPLAIN {trimmed}")
                } else {
                    trimmed.to_string()
                };
                let result = index
                    .query_hql(&effective)
                    .map_err(|e| Hwp2xError::Command(e.format_pretty(&effective)))?;
                let payload = json!({
                    "directory": dir.display().to_string(),
                    "indexedFiles": indexed_files,
                    "skippedFiles": skipped_files,
                    "mode": "hql",
                    "stats": index.stats(),
                    "result": result
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                let req = CorpusSearchRequest::for_query(&query).with_limit(limit.max(1));
                let response = index.search(&req);
                let payload = json!({
                    "directory": dir.display().to_string(),
                    "indexedFiles": indexed_files,
                    "skippedFiles": skipped_files,
                    "mode": "bm25f",
                    "stats": index.stats(),
                    "response": response
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            }
        }
        Commands::InteropExport {
            file,
            format,
            output,
        } => {
            let doc = parse_with_context(&file)?;
            let fmt_lower = format.trim().to_ascii_lowercase();
            let bytes: Vec<u8> = match fmt_lower.as_str() {
                "docx" => interop::export_docx(&doc)?,
                "odt" => interop::export_odt(&doc)?,
                "rtf" => interop::export_rtf(&doc)?,
                "latex" | "tex" => {
                    interop::export_latex(&doc, &LatexOptions::default()).into_bytes()
                }
                "epub" | "epub3" => interop::export_epub(&doc, &EpubOptions::default())?,
                other => {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Unsupported interop export format: '{other}'"
                    ))
                    .with_context(
                        DiagnosticContext::new()
                            .with_file(file.display().to_string())
                            .with_hint("Use --format docx|odt|rtf|latex (or epub)."),
                    ));
                }
            };
            ensure_parent_dir(&output)?;
            std::fs::write(&output, &bytes)?;
            let payload = json!({
                "input": file.display().to_string(),
                "output": output.display().to_string(),
                "format": fmt_lower,
                "bytes": bytes.len()
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        Commands::McpServe => {
            let mut server = McpServer::new();
            server.serve_stdio()?;
        }
    }
    Ok(0)
}

fn ensure_parent_dir(path: &Path) -> crate::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn parse_rag_table_format(name: &str) -> crate::Result<LinearizeFormat> {
    match name.trim().to_ascii_lowercase().as_str() {
        "otsl" => Ok(LinearizeFormat::Otsl),
        "markdown" | "md" => Ok(LinearizeFormat::Markdown),
        "html" => Ok(LinearizeFormat::Html),
        "json" | "json-records" | "json_records" => Ok(LinearizeFormat::JsonRecords),
        "triples" | "kv" | "key-value-triples" | "key_value_triples" => {
            Ok(LinearizeFormat::KeyValueTriples)
        }
        "korean" | "natural-korean" | "natural_korean" => Ok(LinearizeFormat::NaturalKorean),
        other => Err(Hwp2xError::Command(format!(
            "Unsupported --table-format '{other}'"
        ))
        .with_context(DiagnosticContext::new().with_hint(
            "Use one of: otsl, markdown, html, json-records, key-value-triples, natural-korean.",
        ))),
    }
}

/// Renders and writes multi-page outputs via a lock-free dynamic work-stealing `AtomicUsize`
/// index queue across `available_parallelism()` threads inside `std::thread::scope`, returning
/// written paths in deterministic ascending page order.
fn export_pages_parallel<F>(
    page_trees: &[(usize, Arc<PageLayerTree>)],
    render_and_write: F,
) -> crate::Result<Vec<(usize, PathBuf)>>
where
    F: Fn(usize, &PageLayerTree) -> crate::Result<PathBuf> + Sync,
{
    if page_trees.len() <= 1 {
        let mut out = Vec::with_capacity(page_trees.len());
        for (idx, tree) in page_trees {
            out.push((*idx, render_and_write(*idx, tree)?));
        }
        return Ok(out);
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(page_trees.len());
    let next_idx = AtomicUsize::new(0);
    let next_ref = &next_idx;
    let render_ref = &render_and_write;

    let worker_results: Vec<crate::Result<Vec<(usize, PathBuf)>>> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(s.spawn(move || {
                let mut local = Vec::new();
                loop {
                    let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                    if pos >= page_trees.len() {
                        break;
                    }
                    let (page_idx, ref tree) = page_trees[pos];
                    local.push((page_idx, render_ref(page_idx, tree)?));
                }
                Ok(local)
            }));
        }
        handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| {
                    Err(Hwp2xError::Command(
                        "Page export worker thread panicked".to_string(),
                    ))
                })
            })
            .collect()
    });

    let mut written = Vec::with_capacity(page_trees.len());
    for res in worker_results {
        written.extend(res?);
    }
    written.sort_by_key(|(idx, _)| *idx);
    Ok(written)
}

enum CorpusFileOutcome {
    Ok {
        fmt_key: &'static str,
        parse_ms: f64,
        svg_rendered: bool,
    },
    EncryptedSkipped,
    LayoutFailed {
        fmt_key: &'static str,
        parse_ms: f64,
        file: String,
        stage: &'static str,
        error: String,
        bucket: String,
    },
    ParseFailed {
        file: String,
        stage: &'static str,
        error: String,
        bucket: String,
    },
}

fn run_corpus_file(path: &Path, render_svg: bool) -> CorpusFileOutcome {
    let path_str = path.display().to_string();
    let t_parse = Instant::now();
    let parse_outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parser::parse_file(path)));
    let parse_ms = t_parse.elapsed().as_secs_f64() * 1000.0;

    match parse_outcome {
        Ok(Ok(doc)) => {
            let fmt_key = doc.format.as_str();
            let core = DocumentCore::new(doc);
            let layout_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let pages = core.layout_pages_shared();
                if pages.is_empty() {
                    return Err("Pagination returned 0 pages".to_string());
                }
                if render_svg {
                    let tree = core
                        .build_page_layer_tree_shared(0)
                        .ok_or_else(|| "Missing page 0 layer tree".to_string())?;
                    let rendered = svg::render_page_svg(&tree, false);
                    if !rendered.contains("<svg") {
                        return Err("SVG output missing <svg root".to_string());
                    }
                }
                Ok(())
            }));

            match layout_outcome {
                Ok(Ok(())) => CorpusFileOutcome::Ok {
                    fmt_key,
                    parse_ms,
                    svg_rendered: render_svg,
                },
                Ok(Err(msg)) => CorpusFileOutcome::LayoutFailed {
                    fmt_key,
                    parse_ms,
                    file: path_str,
                    stage: if render_svg {
                        "layout_or_svg"
                    } else {
                        "layout"
                    },
                    bucket: msg.clone(),
                    error: msg,
                },
                Err(payload) => {
                    let msg = format!("panic: {}", panic_payload_to_string(payload.as_ref()));
                    CorpusFileOutcome::LayoutFailed {
                        fmt_key,
                        parse_ms,
                        file: path_str,
                        stage: "layout_or_svg_panic",
                        bucket: msg.clone(),
                        error: msg,
                    }
                }
            }
        }
        Ok(Err(err)) => {
            let msg = err.to_string();
            if is_encrypted_or_unsupported_error(&err, &msg) {
                CorpusFileOutcome::EncryptedSkipped
            } else {
                let bucket = normalize_error_bucket(&msg);
                CorpusFileOutcome::ParseFailed {
                    file: path_str,
                    stage: "parse",
                    error: msg,
                    bucket,
                }
            }
        }
        Err(payload) => {
            let msg = format!("panic: {}", panic_payload_to_string(payload.as_ref()));
            CorpusFileOutcome::ParseFailed {
                file: path_str,
                stage: "parse_panic",
                bucket: msg.clone(),
                error: msg,
            }
        }
    }
}

fn collect_corpus_files(path: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if path.is_file() {
        if is_corpus_document(path) {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let p = entry.path();
        let ftype = entry.file_type()?;
        if ftype.is_dir() {
            collect_corpus_files(&p, out)?;
        } else if ftype.is_file() && is_corpus_document(&p) {
            out.push(p);
        }
    }
    Ok(())
}

fn is_corpus_document(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| matches!(ext.to_ascii_lowercase().as_str(), "hwp" | "hwpx" | "hml"))
        .unwrap_or(false)
}

fn is_encrypted_or_unsupported_error(err: &Hwp2xError, msg: &str) -> bool {
    if matches!(err.root_cause(), Hwp2xError::Unsupported(_)) {
        return true;
    }
    let lower = msg.to_lowercase();
    lower.contains("encrypt")
        || lower.contains("password")
        || lower.contains("drm")
        || lower.contains("암호")
}

fn normalize_error_bucket(msg: &str) -> String {
    let trimmed = msg.trim();
    if trimmed.chars().count() > 120 {
        let prefix: String = trimmed.chars().take(120).collect();
        format!("{prefix}...")
    } else {
        trimmed.to_string()
    }
}

fn panic_payload_to_string(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn pick_benchmark_term(doc: &Document) -> String {
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            let text = p.plain_text();
            for word in text.split(|c: char| !c.is_alphanumeric()) {
                if word.chars().count() >= 3 {
                    return word.to_string();
                }
            }
        }
    }
    "문서".to_string()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests;
