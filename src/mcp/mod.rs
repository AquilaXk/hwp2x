use crate::document_core::editor::cursor::NodePath;
use crate::document_core::editor::pro::KoreanLinter;
use crate::document_core::forms::{
    FlattenOptions, FormRuntime, export_runtime_json, export_runtime_xfdf, flatten_forms,
    flatten_lossless_forms, import_form_json, import_lossless_form_json, import_lossless_xfdf,
    import_xfdf,
};
use crate::document_core::query_opt::DocumentIndexV4;
use crate::document_core::query_opt::corpus::{CorpusIndex, CorpusSearchRequest};
use crate::document_core::query_opt::ext::execute_hql;
use crate::document_core::query_optimizer::StyleFilter;
use crate::document_core::rag::{ChunkOptions, LinearizeFormat, chunk_document, chunks_to_jsonl};
use crate::document_core::scripting::{VmLimits, run_script_with_limits};
use crate::document_core::{
    CaretPos, ConflictPolicy, DocumentCore, EditCommand, ParameterSet, QueryExpr, QueryOptions,
    QueryPlanner, compare_png_bytes, eval_cell_formula_value, export_doclang, export_doclang_xml,
    export_otsl_tables, merge_documents_with_policy, parse_doclang, parse_doclang_with_vars,
    recalculate_table_report,
};
use crate::dx::template::{TemplateContext, TemplateEngine, TemplateOptions};
use crate::error::{Hwp2xError, Result};
use crate::interop::{self, LatexOptions};
use crate::model::diff_patch::canonicalizer::{
    CanonicalizeConfig, canonicalize_document_with_config,
};
use crate::model::diff_patch::three_way_merge::{
    ConflictPolicy as AstConflictPolicy, merge_documents_with_policy as merge_ast_documents,
};
use crate::model::diff_patch::{
    UnifiedDiffOptions, diff_documents as diff_ast_documents, encode_h2mp,
    format_document_unified_diff,
};
use crate::model::{Document, DocumentFormat, DocumentLossless, InlineControl, Paragraph, Table};
use crate::ooxml_chart::{paint_ops_to_svg, render_chart_ops};
use crate::parser;
use crate::parser::forensics_pro::{ForensicsConfig, ParserForensicsEngine};
use crate::renderer::equation::bridge::{
    MathDisplayMode, ast_to_eqedit, ast_to_latex, ast_to_mathml, latex_to_ast, mathml_to_ast,
    omml_to_ast,
};
use crate::renderer::equation::parse_equation;
use crate::renderer::equation::render_pro2::{
    MathSyntaxFormat, SymPyConfig, emit_math_syntax, normalize_eq_ast, parse_math_syntax,
};
use crate::renderer::html_export::epub_pro::{WebPublishConfig, WebPublishMode, WebPublisherPro};
use crate::renderer::html_export::{
    FixedHtmlOptions, SemanticHtmlOptions, render_document_to_fixed_html,
    render_document_to_semantic_html,
};
use crate::renderer::pdf_pro::print_pro::{
    PdfPrintProEngine, PdfPrintStandard, PrintProductionConfig,
};
use crate::renderer::png_pro::PngEncodeOptions;
use crate::renderer::visual_diff_pro::{
    DiagnosticImageKind, VisualDiffConfig, VisualDiffProEngine,
};
use crate::renderer::{pdf, png, svg};
use crate::serializer::archive_pro::cfb_defrag::{CfbDefragOptions, defragment_cfb_with_options};
use crate::serializer::{self, SerializeFormat, SerializeOptions};
use crate::validator::pro::{AutoFixOptions, auto_fix_document};
use crate::validator::{ValidationProfile, validate_document_lossless};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
}

/// Stateful MCP server exposing 57 unified clean-room tools (single-shot, PDF import,
/// DocLang/OTSL, HTML5/Markdown/EPUB3, cross-office DOCX/ODT/RTF/LaTeX, HQL & Corpus BM25F,
/// AI/RAG chunking, split-run TemplateEngine, Auto-Fix, Forensics Pro, Korean Linter,
/// AST diff/3-way merge/canonicalizer, multi-syntax equation conversion, sandboxed HwpScript VM,
/// perceptual visual diff, CFB defrag, PDF/X-4 & PDF/UA-1 preflight, interactive forms,
/// and session-based `hwp_doc_*`).
pub struct McpServer {
    sessions: HashMap<String, DocumentCore>,
    next_session: u64,
}

impl Default for McpServer {
    fn default() -> Self {
        Self::new()
    }
}

impl McpServer {
    pub fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            next_session: 1,
        }
    }

    pub fn tool_definitions() -> Value {
        Value::Array(vec![
            json!({
                "name": "hwp_info",
                "description": "Inspect format, version, sections, paragraphs, tables, fields, and fonts of an HWP/HWPX/HML/HWP3 file.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_search",
                "description": "Search text across paragraphs and table cells in an HWP/HWPX/HML document.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "query": { "type": "string" }
                    },
                    "required": ["path", "query"]
                }
            }),
            json!({
                "name": "hwp_fill_fields",
                "description": "Fill click-here/named fields in an HWP/HWPX document and save to output path.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" },
                        "data": { "type": "object" }
                    },
                    "required": ["path", "data"]
                }
            }),
            json!({
                "name": "hwp_validate",
                "description": "Validate document formatting, structural integrity, public-official compliance, or WCAG 2.1 accessibility (structural|public-official|accessibility|comprehensive).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "profile": {
                            "type": "string",
                            "enum": ["default", "structural", "public-official", "accessibility", "comprehensive"],
                            "default": "default"
                        }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_to_markdown",
                "description": "Convert document content and tables to Markdown.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_to_html",
                "description": "Convert document content to semantic HTML.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "include_css": { "type": "boolean", "default": true }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_export_svg",
                "description": "Render a 0-indexed page of a document to layered SVG.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "page": { "type": "integer", "default": 0 },
                        "debug_overlay": { "type": "boolean", "default": false },
                        "text_as_paths": { "type": "boolean", "default": false }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_export_png",
                "description": "Rasterize a 0-indexed page of a document to PNG (returned as base64 or written to output path).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "page": { "type": "integer", "default": 0 },
                        "dpi": { "type": "number", "default": 150.0 },
                        "output": { "type": "string" }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_export_pdf",
                "description": "Export document to byte-reproducible PDF on disk.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" },
                        "text_as_paths": { "type": "boolean", "default": true }
                    },
                    "required": ["path", "output"]
                }
            }),
            json!({
                "name": "hwp_import_pdf",
                "description": "Import a PDF (1.4-1.7) file into an editable or fidelity HWP 5.0 / HWPX / HML document.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" },
                        "profile": {
                            "type": "string",
                            "enum": ["editable", "fidelity"],
                            "default": "editable"
                        },
                        "max_pages": { "type": "integer" }
                    },
                    "required": ["path", "output"]
                }
            }),
            json!({
                "name": "hwp_open",
                "description": "Open a document into an in-memory session to avoid reparsing on repeated queries/edits.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_doc_info",
                "description": "Get metadata for an opened document session.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "session_id": { "type": "string" } },
                    "required": ["session_id"]
                }
            }),
            json!({
                "name": "hwp_doc_search",
                "description": "Search inside an opened document session.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "query": { "type": "string" }
                    },
                    "required": ["session_id", "query"]
                }
            }),
            json!({
                "name": "hwp_doc_edit",
                "description": "Apply a CQRS EditCommand JSON payload to an opened document session.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "command": { "type": "object" }
                    },
                    "required": ["session_id", "command"]
                }
            }),
            json!({
                "name": "hwp_doc_fill_fields",
                "description": "Fill named fields inside an opened document session.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "data": { "type": "object" }
                    },
                    "required": ["session_id", "data"]
                }
            }),
            json!({
                "name": "hwp_doc_recalc",
                "description": "Recalculate all table formulas inside an opened document session.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "session_id": { "type": "string" } },
                    "required": ["session_id"]
                }
            }),
            json!({
                "name": "hwp_doc_hwpctl",
                "description": "Execute a Hancom hwpctl-compatible action on an opened session.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "action": { "type": "string" },
                        "params": { "type": "object" }
                    },
                    "required": ["session_id", "action"]
                }
            }),
            json!({
                "name": "hwp_doc_save",
                "description": "Save an opened document session to .hwp, .hwpx, .hml, .hwp3, .html, .md, or .dl.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["session_id", "output"]
                }
            }),
            json!({
                "name": "hwp_doc_close",
                "description": "Close and free an opened document session.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "session_id": { "type": "string" } },
                    "required": ["session_id"]
                }
            }),
            json!({
                "name": "hwp_doclang_compile",
                "description": "Compile declarative doclang markup (source string or .dl path) with optional template variables into HWP5/HWPX/HML/HTML/Markdown or an open session.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "source": { "type": "string" },
                        "path": { "type": "string" },
                        "vars": { "type": "object" },
                        "output": { "type": "string" },
                        "open_session": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "hwp_doclang_export",
                "description": "Export an HWP/HWPX/HML/HWP3 document or open session into declarative doclang text (or semantic DocLang XML with loss report).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "xml": { "type": "boolean", "default": false },
                        "output": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_export_otsl",
                "description": "Export all document tables in OTSL (Optimized Table Structure Language) format for LLM/RAG pipelines.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_export_html",
                "description": "Export document to standalone fixed-layout or accessible semantic HTML5.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "mode": {
                            "type": "string",
                            "enum": ["fixed", "semantic"],
                            "default": "semantic"
                        },
                        "include_toc": { "type": "boolean", "default": true },
                        "embed_styles": { "type": "boolean", "default": true },
                        "output": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_export_markdown",
                "description": "Export document to deterministic GFM Markdown with tables, headings, links, and equations.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_merge_documents",
                "description": "Perform a deterministic 3-way structural merge across base, ours, and theirs documents with configurable conflict policy.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": { "type": "string" },
                        "ours": { "type": "string" },
                        "theirs": { "type": "string" },
                        "output": { "type": "string" },
                        "policy": {
                            "type": "string",
                            "enum": ["fail", "ours", "theirs", "mark"],
                            "default": "mark"
                        }
                    },
                    "required": ["base", "ours", "theirs"]
                }
            }),
            json!({
                "name": "hwp_scan_threats",
                "description": "Scan a document for hidden text, prompt injection, Unicode BiDi trojans, zero-width steganography, PII leaks, scripts, macros/OLE, and dangerous links.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_redact_pii",
                "description": "Irreversibly detect and redact Korean RRN/BRN, phone numbers, emails, credit cards, IBANs, and IPv4 addresses.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" },
                        "replacement": { "type": "string", "default": "[REDACTED]" }
                    }
                }
            }),
            json!({
                "name": "hwp_query_advanced",
                "description": "Execute Query Optimizer v3 queries with trigram prefilter, ReDoS-safe bounded regex, style bitmaps, spatial/page filters, and Okapi BM25 ranking.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "query": { "type": "object" },
                        "contains": { "type": "string" },
                        "token": { "type": "string" },
                        "regex": { "type": "string" },
                        "phrase": { "type": "array", "items": { "type": "string" } },
                        "field_name": { "type": "string" },
                        "field_value": { "type": "string" },
                        "section": { "type": "integer" },
                        "in_table": { "type": "boolean" },
                        "has_equation": { "type": "boolean" },
                        "bold": { "type": "boolean" },
                        "italic": { "type": "boolean" },
                        "font": { "type": "string" },
                        "on_page": { "type": "integer" },
                        "bm25": { "type": "boolean", "default": true },
                        "limit": { "type": "integer" },
                        "offset": { "type": "integer", "default": 0 }
                    }
                }
            }),
            json!({
                "name": "hwp_explain_query",
                "description": "Generate a cost-based Query Optimizer v3 ExplainPlan (estimated/actual rows, selectivity, index hits, access strategies).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "query": { "type": "object" },
                        "contains": { "type": "string" },
                        "token": { "type": "string" },
                        "regex": { "type": "string" },
                        "bold": { "type": "boolean" },
                        "italic": { "type": "boolean" },
                        "font": { "type": "string" },
                        "in_table": { "type": "boolean" },
                        "section": { "type": "integer" }
                    }
                }
            }),
            json!({
                "name": "hwp_validate_accessibility",
                "description": "Audit WCAG 2.1 AA / KWCAG 2.2 accessibility rules (alt text, heading hierarchy, table headers, contrast math, descriptive links).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "comprehensive": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "hwp_hit_test",
                "description": "Interactive layout hit-testing, caret bounding-box geometry, and multi-line selection rectangles.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "page": { "type": "integer", "default": 0 },
                        "x": { "type": "number" },
                        "y": { "type": "number" },
                        "caret": {
                            "type": "object",
                            "properties": {
                                "section": { "type": "integer" },
                                "paragraph": { "type": "integer" },
                                "charOffset": { "type": "integer" }
                            }
                        },
                        "selection": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "object" },
                                "end": { "type": "object" }
                            }
                        }
                    }
                }
            }),
            json!({
                "name": "hwp_table_formula_eval",
                "description": "Evaluate a 60+ function Hancom/spreadsheet table cell formula or recalculate all tables with Kahn DAG cycle detection.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "table_index": { "type": "integer", "default": 0 },
                        "row": { "type": "integer", "default": 0 },
                        "col": { "type": "integer", "default": 0 },
                        "formula": { "type": "string" },
                        "recalculate_all": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "hwp_extract_charts",
                "description": "Extract embedded charts (titles, chart families, categories, data series, and optional rendered SVGs) from a document.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "include_svg": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "hwp_inspect_lossless",
                "description": "Parse an HWP5/HWPX/HML/HWP3 file losslessly and report UnknownPreservation, provenance, seals, FileHeader flags, extra streams, and comprehensive validation.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "password": { "type": "string" }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_render_diff",
                "description": "Compute pixel-level visual diff (MAE, RMSE, PSNR, 8x8 SSIM) between two PNG images or two rendered document pages.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "img_a": { "type": "string" },
                        "img_b": { "type": "string" },
                        "doc_a": { "type": "string" },
                        "doc_b": { "type": "string" },
                        "page": { "type": "integer", "default": 0 },
                        "dpi": { "type": "number", "default": 120.0 },
                        "threshold": { "type": "number", "default": 2.0 },
                        "diff_out": { "type": "string" }
                    }
                }
            }),
            // --- Campaign 2 (Waves 12-20) Flagship MCP Tools (22 new tools -> 57 total) ---
            json!({
                "name": "hwp_hql_query",
                "description": "Execute a declarative HQL (HWP Query Language) query with Roaring BitSet, Hangul Choseong prefix, Jamo fuzzy matching, and optional EXPLAIN ANALYZE plan.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "query": { "type": "string" },
                        "explain": { "type": "boolean", "default": false }
                    },
                    "required": ["query"]
                }
            }),
            json!({
                "name": "hwp_rag_chunk",
                "description": "Extract AI/RAG layout-aware hierarchical chunks with Korean/CJK token estimation, heading breadcrumbs, atomic tables/equations, and optional JSONL output.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "max_tokens": { "type": "integer", "default": 512 },
                        "overlap_sentences": { "type": "integer", "default": 1 },
                        "table_format": {
                            "type": "string",
                            "enum": ["otsl", "markdown", "html", "json_records", "key_value_triples", "natural_korean"],
                            "default": "markdown"
                        },
                        "inject_breadcrumbs": { "type": "boolean", "default": true },
                        "jsonl": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "hwp_template_fill",
                "description": "Render an HWP/HWPX/HML template with split-run-safe placeholders, loops, conditionals, table row cloning, and automatic formula recalculation.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "data": { "type": "object" },
                        "output": { "type": "string" },
                        "strict": { "type": "boolean", "default": false }
                    },
                    "required": ["data"]
                }
            }),
            json!({
                "name": "hwp_auto_fix",
                "description": "Automatically repair dangling references, page margins, table spans/headers, dangerous hyperlink URIs, hidden/micro text, heading hierarchy, and duplicate styles.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" },
                        "compact_styles": { "type": "boolean", "default": true }
                    }
                }
            }),
            json!({
                "name": "hwp_forensics_audit",
                "description": "Run byte-level forensics: ZIP/deflate bomb guards, XXE/Billion-Laughs, embedded exploits, polyglot payloads, DRM/FileHeader flags, and hidden privacy/PII leak audit.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "profile": {
                            "type": "string",
                            "enum": ["default", "strict", "recovery", "fast_triage"],
                            "default": "default"
                        }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_korean_lint",
                "description": "Run real-time pure-Rust Korean orthography and spacing linter (dependent nouns, counters, auxiliary verbs, confusable spellings, punctuation) on a document or raw text.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "text": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_diff_documents",
                "description": "Compute a Patience+Myers structural AST diff, unified diff text, and optional deterministic binary H2MP patch between two documents.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "file_a": { "type": "string" },
                        "file_b": { "type": "string" },
                        "include_unified": { "type": "boolean", "default": true },
                        "h2mp_out": { "type": "string" }
                    },
                    "required": ["file_a", "file_b"]
                }
            }),
            json!({
                "name": "hwp_merge_three_way",
                "description": "Perform field-level 3-way AST structural merge (disjoint paragraph/run/cell/formatting edits) with configurable conflict policy (ours|theirs|mark|fail).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": { "type": "string" },
                        "ours": { "type": "string" },
                        "theirs": { "type": "string" },
                        "policy": {
                            "type": "string",
                            "enum": ["ours", "theirs", "mark", "fail"],
                            "default": "mark"
                        },
                        "output": { "type": "string" }
                    },
                    "required": ["base", "ours", "theirs"]
                }
            }),
            json!({
                "name": "hwp_export_epub3",
                "description": "Publish a document to a spec-compliant W3C EPUB 3.3 OCF archive (reflowable or fixed-layout) with MathML 3.0 equations and DPUB-ARIA accessibility.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" },
                        "fixed": { "type": "boolean", "default": false },
                        "title": { "type": "string" },
                        "author": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_export_docx",
                "description": "Export a document to deterministic OOXML WordprocessingML (.docx).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_export_odt",
                "description": "Export a document to deterministic OpenDocument Text (.odt).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_export_rtf",
                "description": "Export a document to Korean-aware RTF 1.9 (.rtf).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_export_latex",
                "description": "Export a document to XeLaTeX / kotex source (.tex) with tables, equations, and Korean typography.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" },
                        "document_class": { "type": "string", "default": "article" },
                        "use_kotex": { "type": "boolean", "default": true },
                        "include_title_block": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "hwp_equation_convert",
                "description": "Convert mathematical equations bidirectionally across Hancom EqEdit, LaTeX, Presentation MathML, OMML, Typst, AsciiMath, and SymPy.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "input": { "type": "string" },
                        "from": {
                            "type": "string",
                            "enum": ["eqedit", "latex", "mathml", "omml", "typst", "asciimath", "sympy"]
                        },
                        "to": {
                            "type": "string",
                            "enum": ["eqedit", "latex", "mathml", "typst", "asciimath", "sympy"]
                        },
                        "inline": { "type": "boolean", "default": false }
                    },
                    "required": ["input", "from", "to"]
                }
            }),
            json!({
                "name": "hwp_run_script",
                "description": "Compile and execute a sandboxed HwpScript program against a document or open session with deterministic fuel and memory limits.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "script": { "type": "string" },
                        "max_fuel": { "type": "integer", "default": 1000000 },
                        "output": { "type": "string" }
                    },
                    "required": ["script"]
                }
            }),
            json!({
                "name": "hwp_corpus_search",
                "description": "Index a directory of HWP/HWPX/HML documents and execute BM25F/Block-Max WAND or federated multi-document HQL search.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "dir": { "type": "string" },
                        "query": { "type": "string" },
                        "limit": { "type": "integer", "default": 20 },
                        "hql": { "type": "boolean", "default": false }
                    },
                    "required": ["dir", "query"]
                }
            }),
            json!({
                "name": "hwp_visual_diff",
                "description": "Run perceptual visual regression diff (Wang-Bovik SSIM, 5-scale MS-SSIM, GMSD, CIEDE2000, AA-aware YIQ, clustered regions) with optional Turbo heatmap PNG.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "img_a": { "type": "string" },
                        "img_b": { "type": "string" },
                        "doc_a": { "type": "string" },
                        "doc_b": { "type": "string" },
                        "page": { "type": "integer", "default": 0 },
                        "dpi": { "type": "number", "default": 120.0 },
                        "strict": { "type": "boolean", "default": false },
                        "heatmap_out": { "type": "string" }
                    }
                }
            }),
            json!({
                "name": "hwp_cfb_defrag",
                "description": "Audit and scrub forensic slack bytes from an HWP 5.0 OLE2 CFB container while compacting all live streams into contiguous sectors.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" },
                        "mini_cutoff": { "type": "integer", "default": 4096 }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_canonicalize",
                "description": "Losslessly canonicalize a document AST (merge adjacent runs, strip ghost runs, deduplicate/prune styles & BinData, optional Unicode NFC) with semantic equivalence verification.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "output": { "type": "string" },
                        "normalize_unicode_nfc": { "type": "boolean", "default": false }
                    }
                }
            }),
            json!({
                "name": "hwp_pdf_preflight",
                "description": "Preflight a PDF file for print-production, archival, or accessibility compliance (PDF/X-4, PDF/X-1a, PDF/A-2b, PDF/A-3b, PDF/UA-1, PDF 2.0).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "standard": {
                            "type": "string",
                            "enum": ["pdfx4", "pdfx1a", "pdfa2b", "pdfa3b", "pdfua1", "pdf20"],
                            "default": "pdfx4"
                        }
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "hwp_forms_extract",
                "description": "Extract interactive FormObject controls and ClickHere fields from a document or session as structured field metadata plus JSON or ISO 19444 XFDF.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "format": {
                            "type": "string",
                            "enum": ["json", "xfdf"],
                            "default": "json"
                        }
                    }
                }
            }),
            json!({
                "name": "hwp_forms_fill",
                "description": "Bind JSON or ISO 19444 XFDF data into interactive FormObject controls and ClickHere fields, with optional print-ready flattening.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "session_id": { "type": "string" },
                        "data": { "type": "object" },
                        "xfdf": { "type": "string" },
                        "flatten": { "type": "boolean", "default": false },
                        "output": { "type": "string" }
                    }
                }
            }),
        ])
    }

    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let req: JsonRpcRequest = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(e) => {
                let resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(json!({ "code": -32700, "message": format!("Parse error: {e}") })),
                };
                return serde_json::to_string(&resp).ok();
            }
        };

        let id = req.id?;

        let response = match req.method.as_str() {
            "initialize" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {}, "resources": {} },
                    "serverInfo": {
                        "name": "hwp2x",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                })),
                error: None,
            },
            "ping" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({})),
                error: None,
            },
            "tools/list" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({ "tools": Self::tool_definitions() })),
                error: None,
            },
            "resources/list" => {
                let mut resources = Vec::new();
                let mut sids: Vec<&String> = self.sessions.keys().collect();
                sids.sort();
                for sid in sids {
                    resources.push(json!({
                        "uri": format!("hwp://session/{sid}/info"),
                        "name": format!("Session {sid} Info"),
                        "mimeType": "application/json"
                    }));
                    resources.push(json!({
                        "uri": format!("hwp://session/{sid}/page/0/svg"),
                        "name": format!("Session {sid} Page 0 SVG"),
                        "mimeType": "image/svg+xml"
                    }));
                }
                JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({ "resources": resources })),
                    error: None,
                }
            }
            "resources/read" => {
                let uri = req.params.get("uri").and_then(Value::as_str).unwrap_or("");
                match self.read_resource(uri) {
                    Ok((mime, text)) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(json!({
                            "contents": [{ "uri": uri, "mimeType": mime, "text": text }]
                        })),
                        error: None,
                    },
                    Err(msg) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: None,
                        error: Some(json!({ "code": -32602, "message": msg })),
                    },
                }
            }
            "tools/call" => {
                let name = req.params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match self.dispatch_tool(name, &args) {
                    Ok(payload) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(json!({
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                            }]
                        })),
                        error: None,
                    },
                    Err(err) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(json!({
                            "isError": true,
                            "content": [{
                                "type": "text",
                                "text": err
                            }]
                        })),
                        error: None,
                    },
                }
            }
            other => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: None,
                error: Some(
                    json!({ "code": -32601, "message": format!("Method not found: {other}") }),
                ),
            },
        };

        serde_json::to_string(&response).ok()
    }

    fn read_resource(&self, uri: &str) -> std::result::Result<(&'static str, String), String> {
        let rest = uri
            .strip_prefix("hwp://session/")
            .ok_or_else(|| format!("Unsupported resource URI: {uri}"))?;
        let mut parts = rest.split('/');
        let sid = parts
            .next()
            .ok_or_else(|| format!("Missing session id in URI: {uri}"))?;
        let core = self
            .sessions
            .get(sid)
            .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
        match (parts.next(), parts.next(), parts.next()) {
            (Some("info"), None, None) => {
                let text = serde_json::to_string_pretty(&core.info()).map_err(|e| e.to_string())?;
                Ok(("application/json", text))
            }
            (Some("page"), Some(idx_str), Some("svg")) => {
                let page: usize = idx_str
                    .parse()
                    .map_err(|_| format!("Invalid page index: {idx_str}"))?;
                let tree = core
                    .build_page_layer_tree(page)
                    .ok_or_else(|| format!("Page {page} out of range"))?;
                Ok(("image/svg+xml", svg::render_page_svg(&tree, false)))
            }
            _ => Err(format!("Unsupported session resource path: {uri}")),
        }
    }

    fn resolve_core_readonly(
        &self,
        args: &Value,
    ) -> std::result::Result<std::borrow::Cow<'_, DocumentCore>, String> {
        if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
            let core = self
                .sessions
                .get(sid)
                .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
            Ok(std::borrow::Cow::Borrowed(core))
        } else if let Some(path) = args.get("path").and_then(Value::as_str) {
            let doc = parser::parse_file(path).map_err(|e| e.to_string())?;
            Ok(std::borrow::Cow::Owned(DocumentCore::new(doc)))
        } else {
            Err("Provide either 'path' or 'session_id'".to_string())
        }
    }

    fn dispatch_tool(&mut self, name: &str, args: &Value) -> std::result::Result<Value, String> {
        match name {
            "hwp_info" => {
                let path = req_str(args, "path")?;
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                serde_json::to_value(core.info()).map_err(|e| e.to_string())
            }
            "hwp_search" => {
                let path = req_str(args, "path")?;
                let query = req_str(args, "query")?;
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                serde_json::to_value(core.search(query)).map_err(|e| e.to_string())
            }
            "hwp_fill_fields" => {
                let path = req_str(args, "path")?;
                let output = args.get("output").and_then(Value::as_str).unwrap_or(path);
                let data = args
                    .get("data")
                    .and_then(Value::as_object)
                    .ok_or_else(|| "Missing 'data' object".to_string())?;
                let mut core =
                    DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                let mut filled = 0usize;
                for (k, v) in data {
                    let text = v
                        .as_str()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| v.to_string());
                    core.execute(EditCommand::PutFieldText {
                        name: k.clone(),
                        text,
                    })
                    .map_err(|e| e.to_string())?;
                    filled += 1;
                }
                save_core_to_path(&core, output).map_err(|e| e.to_string())?;
                Ok(json!({ "output": output, "filled": filled, "revision": core.revision() }))
            }
            "hwp_validate" => {
                let path = req_str(args, "path")?;
                let profile_name = args
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                let profile = parse_validation_profile(profile_name);
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                serde_json::to_value(core.validate(&profile)).map_err(|e| e.to_string())
            }
            "hwp_to_markdown" => {
                let path = req_str(args, "path")?;
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                Ok(json!({ "markdown": core.to_markdown() }))
            }
            "hwp_to_html" => {
                let path = req_str(args, "path")?;
                let include_css = args
                    .get("include_css")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                Ok(json!({ "html": core.to_html(include_css) }))
            }
            "hwp_export_svg" => {
                let path = req_str(args, "path")?;
                let page = args.get("page").and_then(Value::as_u64).unwrap_or(0) as usize;
                let debug_overlay = args
                    .get("debug_overlay")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let text_as_paths = args
                    .get("text_as_paths")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                let tree = core
                    .build_page_layer_tree(page)
                    .ok_or_else(|| format!("Page {page} out of range"))?;
                let rendered =
                    svg::render_page_svg_with_options(&tree, debug_overlay, text_as_paths);
                Ok(json!({ "page": page, "svg": rendered }))
            }
            "hwp_export_png" => {
                let path = req_str(args, "path")?;
                let page = args.get("page").and_then(Value::as_u64).unwrap_or(0) as usize;
                let dpi = args.get("dpi").and_then(Value::as_f64).unwrap_or(150.0) as f32;
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                let tree = core
                    .build_page_layer_tree(page)
                    .ok_or_else(|| format!("Page {page} out of range"))?;
                let bytes = png::render_page_png(&tree, dpi).map_err(|e| e.to_string())?;
                if let Some(output) = args.get("output").and_then(Value::as_str) {
                    ensure_parent_dir(output)?;
                    std::fs::write(output, &bytes).map_err(|e| e.to_string())?;
                    Ok(json!({ "page": page, "output": output, "bytes": bytes.len() }))
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    Ok(json!({ "page": page, "bytes": bytes.len(), "png_base64": b64 }))
                }
            }
            "hwp_export_pdf" => {
                let path = req_str(args, "path")?;
                let output = req_str(args, "output")?;
                let text_as_paths = args
                    .get("text_as_paths")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                let total = core.layout_pages().len();
                let trees: Vec<_> = (0..total)
                    .filter_map(|i| core.build_page_layer_tree(i))
                    .collect();
                let bytes = pdf::render_pdf_bytes_with_options(&trees, text_as_paths);
                ensure_parent_dir(output)?;
                std::fs::write(output, &bytes).map_err(|e| e.to_string())?;
                Ok(json!({ "output": output, "pages": trees.len(), "bytes": bytes.len() }))
            }
            "hwp_import_pdf" => {
                let path = req_str(args, "path")?;
                let output = req_str(args, "output")?;
                let profile_str = args
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("editable");
                let profile = match profile_str.to_ascii_lowercase().as_str() {
                    "fidelity" => crate::pdf_import::ImportProfile::Fidelity,
                    "editable" => crate::pdf_import::ImportProfile::Editable,
                    other => {
                        return Err(format!(
                            "Invalid profile '{other}'; expected 'editable' or 'fidelity'"
                        ));
                    }
                };
                let mut resources = crate::pdf_import::PdfResourceProfile::default();
                if let Some(max_pages) = args.get("max_pages").and_then(Value::as_u64) {
                    resources.max_pages = max_pages.max(1) as usize;
                }
                let opts = crate::pdf_import::PdfImportOptions {
                    profile,
                    password: None,
                    resources,
                };
                let pdf_bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                let imported = crate::pdf_import::import_pdf_bytes(&pdf_bytes, &opts)
                    .map_err(|e| e.to_string())?;
                let core = DocumentCore::new(imported.document);
                let info = core.info();
                ensure_parent_dir(output)?;
                save_core_to_path(&core, output).map_err(|e| e.to_string())?;
                Ok(json!({
                    "input": path,
                    "output": output,
                    "profile": profile_str,
                    "stats": imported.stats,
                    "info": info
                }))
            }
            "hwp_open" => {
                let path = req_str(args, "path")?;
                let core = DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                let info = core.info();
                let sid = format!("doc-{}", self.next_session);
                self.next_session += 1;
                self.sessions.insert(sid.clone(), core);
                Ok(json!({ "session_id": sid, "info": info }))
            }
            "hwp_doc_info" => {
                let sid = req_str(args, "session_id")?;
                let core = self
                    .sessions
                    .get(sid)
                    .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                serde_json::to_value(core.info()).map_err(|e| e.to_string())
            }
            "hwp_doc_search" => {
                let sid = req_str(args, "session_id")?;
                let query = req_str(args, "query")?;
                let core = self
                    .sessions
                    .get(sid)
                    .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                serde_json::to_value(core.search(query)).map_err(|e| e.to_string())
            }
            "hwp_doc_edit" => {
                let sid = req_str(args, "session_id")?;
                let cmd_val = args
                    .get("command")
                    .ok_or_else(|| "Missing 'command' object".to_string())?;
                let cmd: EditCommand =
                    serde_json::from_value(cmd_val.clone()).map_err(|e| e.to_string())?;
                let core = self
                    .sessions
                    .get_mut(sid)
                    .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                core.execute(cmd).map_err(|e| e.to_string())?;
                Ok(json!({ "session_id": sid, "revision": core.revision() }))
            }
            "hwp_doc_fill_fields" => {
                let sid = req_str(args, "session_id")?;
                let data = args
                    .get("data")
                    .and_then(Value::as_object)
                    .ok_or_else(|| "Missing 'data' object".to_string())?;
                let core = self
                    .sessions
                    .get_mut(sid)
                    .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                let mut filled = 0usize;
                for (k, v) in data {
                    let text = v
                        .as_str()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| v.to_string());
                    core.execute(EditCommand::PutFieldText {
                        name: k.clone(),
                        text,
                    })
                    .map_err(|e| e.to_string())?;
                    filled += 1;
                }
                Ok(json!({ "session_id": sid, "filled": filled, "revision": core.revision() }))
            }
            "hwp_doc_recalc" => {
                let sid = req_str(args, "session_id")?;
                let core = self
                    .sessions
                    .get_mut(sid)
                    .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                core.execute(EditCommand::RecalculateTables)
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "session_id": sid, "revision": core.revision() }))
            }
            "hwp_doc_hwpctl" => {
                let sid = req_str(args, "session_id")?;
                let action = req_str(args, "action")?;
                let pset: ParameterSet = args
                    .get("params")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let core = self
                    .sessions
                    .get_mut(sid)
                    .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                let ok = core
                    .hwpctl()
                    .execute(action, &pset)
                    .map_err(|e| e.to_string())?;
                Ok(
                    json!({ "session_id": sid, "action": action, "ok": ok, "revision": core.revision() }),
                )
            }
            "hwp_doc_save" => {
                let sid = req_str(args, "session_id")?;
                let output = req_str(args, "output")?;
                let core = self
                    .sessions
                    .get(sid)
                    .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                ensure_parent_dir(output)?;
                save_core_to_path(core, output).map_err(|e| e.to_string())?;
                Ok(json!({ "session_id": sid, "output": output, "saved": true }))
            }
            "hwp_doc_close" => {
                let sid = req_str(args, "session_id")?;
                let existed = self.sessions.remove(sid).is_some();
                Ok(json!({ "session_id": sid, "closed": existed }))
            }
            // --- Wave 8B / 9 Deep MCP Tools (16 new tools -> 35 total) ---
            "hwp_doclang_compile" => {
                let src = if let Some(s) = args.get("source").and_then(Value::as_str) {
                    s.to_string()
                } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                    std::fs::read_to_string(path).map_err(|e| e.to_string())?
                } else {
                    return Err("Provide either 'source' or 'path'".to_string());
                };
                let doc = if let Some(vars_obj) = args.get("vars").and_then(Value::as_object) {
                    let mut map = BTreeMap::new();
                    for (k, v) in vars_obj {
                        let s = v
                            .as_str()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| v.to_string());
                        map.insert(k.clone(), s);
                    }
                    parse_doclang_with_vars(&src, &map).map_err(|e| e.to_string())?
                } else {
                    parse_doclang(&src).map_err(|e| e.to_string())?
                };
                let core = DocumentCore::new(doc);
                let info = core.info();
                let output = args.get("output").and_then(Value::as_str);
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    save_core_to_path(&core, out_path).map_err(|e| e.to_string())?;
                }
                let open_session = args
                    .get("open_session")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let session_id = if open_session {
                    let sid = format!("doc-{}", self.next_session);
                    self.next_session += 1;
                    self.sessions.insert(sid.clone(), core);
                    Some(sid)
                } else {
                    None
                };
                Ok(json!({
                    "info": info,
                    "output": output,
                    "session_id": session_id
                }))
            }
            "hwp_doclang_export" => {
                let core = self.resolve_core_readonly(args)?;
                let as_xml = args.get("xml").and_then(Value::as_bool).unwrap_or(false);
                let output = args.get("output").and_then(Value::as_str);
                if as_xml {
                    let (xml, loss_report) = export_doclang_xml(core.document());
                    if let Some(out_path) = output {
                        ensure_parent_dir(out_path)?;
                        std::fs::write(out_path, &xml).map_err(|e| e.to_string())?;
                    }
                    Ok(json!({
                        "format": "doclang-xml",
                        "output": output,
                        "doclang_xml": xml,
                        "loss_report": loss_report
                    }))
                } else {
                    let dl = export_doclang(core.document());
                    if let Some(out_path) = output {
                        ensure_parent_dir(out_path)?;
                        std::fs::write(out_path, &dl).map_err(|e| e.to_string())?;
                    }
                    Ok(json!({
                        "format": "doclang",
                        "output": output,
                        "doclang": dl
                    }))
                }
            }
            "hwp_export_otsl" => {
                let core = self.resolve_core_readonly(args)?;
                let tables = export_otsl_tables(core.document());
                Ok(json!({
                    "table_count": tables.len(),
                    "tables": tables
                }))
            }
            "hwp_export_html" => {
                let core = self.resolve_core_readonly(args)?;
                let mode = args
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("semantic")
                    .to_ascii_lowercase();
                let include_toc = args
                    .get("include_toc")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let embed_styles = args
                    .get("embed_styles")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let html = match mode.as_str() {
                    "fixed" => {
                        let opts = FixedHtmlOptions {
                            include_toc_sidebar: include_toc,
                            embed_styles,
                            ..FixedHtmlOptions::default()
                        };
                        render_document_to_fixed_html(core.document(), &opts)
                    }
                    "semantic" => {
                        let opts = SemanticHtmlOptions {
                            include_toc,
                            embed_styles,
                            ..SemanticHtmlOptions::default()
                        };
                        render_document_to_semantic_html(core.document(), &opts)
                            .map_err(|e| e.to_string())?
                    }
                    other => {
                        return Err(format!(
                            "Invalid HTML export mode '{other}'; expected 'fixed' or 'semantic'"
                        ));
                    }
                };
                let output = args.get("output").and_then(Value::as_str);
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    std::fs::write(out_path, &html).map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "mode": mode,
                    "bytes": html.len(),
                    "output": output,
                    "html": html
                }))
            }
            "hwp_export_markdown" => {
                let core = self.resolve_core_readonly(args)?;
                let markdown =
                    serializer::serialize_markdown(core.document()).map_err(|e| e.to_string())?;
                let output = args.get("output").and_then(Value::as_str);
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    std::fs::write(out_path, &markdown).map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "bytes": markdown.len(),
                    "output": output,
                    "markdown": markdown
                }))
            }
            "hwp_merge_documents" => {
                let base_path = req_str(args, "base")?;
                let ours_path = req_str(args, "ours")?;
                let theirs_path = req_str(args, "theirs")?;
                let policy_str = args.get("policy").and_then(Value::as_str).unwrap_or("mark");
                let policy = parse_conflict_policy(policy_str)?;
                let base_doc = parser::parse_file(base_path).map_err(|e| e.to_string())?;
                let ours_doc = parser::parse_file(ours_path).map_err(|e| e.to_string())?;
                let theirs_doc = parser::parse_file(theirs_path).map_err(|e| e.to_string())?;
                let result = merge_documents_with_policy(&base_doc, &ours_doc, &theirs_doc, policy);
                let output = args.get("output").and_then(Value::as_str);
                if let Some(out_path) = output
                    && !(policy == ConflictPolicy::FailOnConflict && result.has_conflicts)
                {
                    let merged_core = DocumentCore::new(result.merged.clone());
                    ensure_parent_dir(out_path)?;
                    save_core_to_path(&merged_core, out_path).map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "policy": policy_str,
                    "has_conflicts": result.has_conflicts,
                    "auto_merged_changes": result.auto_merged_changes,
                    "conflict_count": result.conflicts.len(),
                    "conflicts": result.conflicts,
                    "output": output
                }))
            }
            "hwp_scan_threats" => {
                let core = self.resolve_core_readonly(args)?;
                serde_json::to_value(core.scan_threats()).map_err(|e| e.to_string())
            }
            "hwp_redact_pii" => {
                let replacement = args
                    .get("replacement")
                    .and_then(Value::as_str)
                    .unwrap_or("[REDACTED]");
                if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
                    let core = self
                        .sessions
                        .get_mut(sid)
                        .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                    let report = core.redact_pii(replacement);
                    Ok(json!({
                        "session_id": sid,
                        "revision": core.revision(),
                        "report": report
                    }))
                } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                    let mut core =
                        DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                    let report = core.redact_pii(replacement);
                    let output = args.get("output").and_then(Value::as_str);
                    if let Some(out_path) = output {
                        ensure_parent_dir(out_path)?;
                        save_core_to_path(&core, out_path).map_err(|e| e.to_string())?;
                    }
                    Ok(json!({
                        "input": path,
                        "output": output,
                        "report": report
                    }))
                } else {
                    Err("Provide either 'path' or 'session_id'".to_string())
                }
            }
            "hwp_query_advanced" => {
                let core = self.resolve_core_readonly(args)?;
                let expr = build_query_expr_from_json(args)?;
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize);
                let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                let sort_by_score = args.get("bm25").and_then(Value::as_bool).unwrap_or(true);
                let opts = QueryOptions {
                    limit,
                    offset,
                    sort_by_score,
                };
                let res = core.run_query_with_options(&expr, &opts);
                Ok(json!({
                    "elapsed_us": res.elapsed_us,
                    "cache_hit": res.cache_hit,
                    "hit_count": res.hits.len(),
                    "hits": res.hits,
                    "scored_hits": res.scored_hits,
                    "explain": res.plan.explain()
                }))
            }
            "hwp_explain_query" => {
                let core = self.resolve_core_readonly(args)?;
                let expr = build_query_expr_from_json(args)?;
                let idx = core.document_index();
                let explain = QueryPlanner::new(&idx).explain(&expr);
                Ok(json!({
                    "explain_text": explain.to_text(),
                    "plan": explain
                }))
            }
            "hwp_validate_accessibility" => {
                let core = self.resolve_core_readonly(args)?;
                let comprehensive = args
                    .get("comprehensive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let profile = if comprehensive {
                    ValidationProfile::comprehensive()
                } else {
                    ValidationProfile::accessibility()
                };
                serde_json::to_value(core.validate(&profile)).map_err(|e| e.to_string())
            }
            "hwp_hit_test" => {
                let core = self.resolve_core_readonly(args)?;
                let page = args.get("page").and_then(Value::as_u64).unwrap_or(0) as usize;
                let hit = if let (Some(x), Some(y)) = (
                    args.get("x").and_then(Value::as_f64),
                    args.get("y").and_then(Value::as_f64),
                ) {
                    core.hit_test_point(page, x, y)
                } else {
                    None
                };
                let caret_pos = args
                    .get("caret")
                    .and_then(|v| serde_json::from_value::<CaretPos>(v.clone()).ok())
                    .or(hit);
                let caret_rect = caret_pos.and_then(|pos| core.caret_geometry(pos));
                let sel_rects = if let Some(sel) = args.get("selection") {
                    let s = sel
                        .get("start")
                        .and_then(|v| serde_json::from_value::<CaretPos>(v.clone()).ok());
                    let e = sel
                        .get("end")
                        .and_then(|v| serde_json::from_value::<CaretPos>(v.clone()).ok());
                    match (s, e) {
                        (Some(start), Some(end)) => core.selection_rects(start, end),
                        _ => Vec::new(),
                    }
                } else {
                    Vec::new()
                };
                Ok(json!({
                    "page": page,
                    "hit": hit,
                    "caret_rect": caret_rect,
                    "selection_rects": sel_rects
                }))
            }
            "hwp_table_formula_eval" => {
                let core = self.resolve_core_readonly(args)?;
                let recalc_all = args
                    .get("recalculate_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tables = collect_tables(core.document());
                if recalc_all {
                    let mut reports = Vec::new();
                    for (idx, tbl) in tables.iter().enumerate() {
                        let mut cloned = (*tbl).clone();
                        let rep =
                            recalculate_table_report(&mut cloned).map_err(|e| e.to_string())?;
                        reports.push(json!({ "table_index": idx, "report": rep }));
                    }
                    Ok(json!({
                        "table_count": tables.len(),
                        "reports": reports
                    }))
                } else {
                    let table_index =
                        args.get("table_index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let row = args.get("row").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let col = args.get("col").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let formula = req_str(args, "formula")?;
                    let table = tables
                        .get(table_index)
                        .ok_or_else(|| format!("Table index {table_index} out of range"))?;
                    let val = eval_cell_formula_value(table, row, col, formula);
                    Ok(json!({
                        "table_index": table_index,
                        "row": row,
                        "col": col,
                        "formula": formula,
                        "display": val.to_display_string(),
                        "value": val
                    }))
                }
            }
            "hwp_extract_charts" => {
                let core = self.resolve_core_readonly(args)?;
                let include_svg = args
                    .get("include_svg")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut charts = Vec::new();
                for (s_idx, sec) in core.document().sections.iter().enumerate() {
                    for (p_idx, para) in sec.paragraphs.iter().enumerate() {
                        collect_charts_in_paragraph(para, s_idx, p_idx, include_svg, &mut charts);
                    }
                }
                Ok(json!({
                    "chart_count": charts.len(),
                    "charts": charts
                }))
            }
            "hwp_inspect_lossless" => {
                let path = req_str(args, "path")?;
                let password = args.get("password").and_then(Value::as_str);
                let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                let lossless = match parser::detect_format(&bytes) {
                    Some(DocumentFormat::Hwp5) => {
                        parser::hwp5::parse_hwp5_lossless_with_password(&bytes, password)
                            .map_err(|e| e.to_string())?
                    }
                    Some(DocumentFormat::Hwpx) => {
                        parser::hwpx::parse_hwpx_lossless(&bytes, password)
                            .map_err(|e| e.to_string())?
                    }
                    Some(DocumentFormat::Hml) => {
                        let xml = std::str::from_utf8(&bytes)
                            .map_err(|e| format!("HML file is not valid UTF-8: {e}"))?;
                        parser::hml::parse_hml_lossless(xml).map_err(|e| e.to_string())?
                    }
                    Some(DocumentFormat::Hwp3) => {
                        parser::hwp3::parse_hwp3_lossless(&bytes, password)
                            .map_err(|e| e.to_string())?
                    }
                    _ => {
                        return Err("Unsupported or unrecognized format for lossless inspection"
                            .to_string());
                    }
                };
                let val_report =
                    validate_document_lossless(&lossless, &ValidationProfile::comprehensive());
                let extra_stream_names: Vec<&String> =
                    lossless.preservation.extra_streams.keys().collect();
                let hwpx_aux_names: Vec<&String> =
                    lossless.preservation.hwpx_aux_entries.keys().collect();
                Ok(json!({
                    "path": path,
                    "original_format": lossless.provenance.original_format,
                    "version": lossless.document.version.to_string(),
                    "file_header": lossless.file_header,
                    "summary": lossless.summary_info,
                    "section_count": lossless.document.sections.len(),
                    "section_defs_count": lossless.section_defs.len(),
                    "paragraph_exts_count": lossless.paragraph_exts.len(),
                    "rich_tables_count": lossless.rich_tables.len(),
                    "has_preview": lossless.preview.is_some(),
                    "bin_data_count": lossless.document.doc_info.bin_data.len(),
                    "preservation": {
                        "is_empty": lossless.preservation.is_empty(),
                        "raw_record_count": lossless.preservation.raw_records.len(),
                        "trailing_bytes_len": lossless.preservation.trailing_bytes.len(),
                        "unknown_xml_element_count": lossless.preservation.unknown_xml_elements.len(),
                        "unknown_xml_attr_count": lossless.preservation.unknown_xml_attrs.len(),
                        "extra_streams": extra_stream_names,
                        "hwpx_aux_entries": hwpx_aux_names
                    },
                    "validation": val_report
                }))
            }
            "hwp_render_diff" => {
                let threshold = args.get("threshold").and_then(Value::as_f64).unwrap_or(2.0);
                let diff_out = args.get("diff_out").and_then(Value::as_str);
                let (bytes_a, bytes_b) = if let (Some(img_a), Some(img_b)) = (
                    args.get("img_a").and_then(Value::as_str),
                    args.get("img_b").and_then(Value::as_str),
                ) {
                    (
                        std::fs::read(img_a).map_err(|e| e.to_string())?,
                        std::fs::read(img_b).map_err(|e| e.to_string())?,
                    )
                } else if let (Some(doc_a), Some(doc_b)) = (
                    args.get("doc_a").and_then(Value::as_str),
                    args.get("doc_b").and_then(Value::as_str),
                ) {
                    let page = args.get("page").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let dpi = args.get("dpi").and_then(Value::as_f64).unwrap_or(120.0) as f32;
                    let core_a =
                        DocumentCore::new(parser::parse_file(doc_a).map_err(|e| e.to_string())?);
                    let core_b =
                        DocumentCore::new(parser::parse_file(doc_b).map_err(|e| e.to_string())?);
                    let tree_a = core_a
                        .build_page_layer_tree(page)
                        .ok_or_else(|| format!("doc_a page {page} out of range"))?;
                    let tree_b = core_b
                        .build_page_layer_tree(page)
                        .ok_or_else(|| format!("doc_b page {page} out of range"))?;
                    (
                        png::render_page_png(&tree_a, dpi).map_err(|e| e.to_string())?,
                        png::render_page_png(&tree_b, dpi).map_err(|e| e.to_string())?,
                    )
                } else {
                    return Err(
                        "Provide either ('img_a', 'img_b') or ('doc_a', 'doc_b')".to_string()
                    );
                };
                let mut diff_png_buf = Vec::new();
                let report = compare_png_bytes(
                    &bytes_a,
                    &bytes_b,
                    if diff_out.is_some() {
                        Some(&mut diff_png_buf)
                    } else {
                        None
                    },
                )
                .map_err(|e| e.to_string())?;
                if let Some(out_path) = diff_out {
                    ensure_parent_dir(out_path)?;
                    std::fs::write(out_path, &diff_png_buf).map_err(|e| e.to_string())?;
                }
                let passed = report.mismatch_percent <= threshold;
                Ok(json!({
                    "threshold": threshold,
                    "passed": passed,
                    "diff_out": diff_out,
                    "report": report
                }))
            }
            // --- Campaign 2 (Waves 12-20) Flagship MCP Tool Handlers (22 new tools -> 57 total) ---
            "hwp_hql_query" => {
                let core = self.resolve_core_readonly(args)?;
                let query = req_str(args, "query")?.trim();
                let explain = args
                    .get("explain")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let effective_query =
                    if explain && !query.to_ascii_uppercase().starts_with("EXPLAIN") {
                        format!("EXPLAIN ANALYZE {query}")
                    } else {
                        query.to_string()
                    };
                let index = DocumentIndexV4::build(core.document(), core.revision());
                let exec = execute_hql(&effective_query, &index)
                    .map_err(|e| e.format_pretty(&effective_query))?;
                let hit_count = exec.result.as_ref().map_or(0, |r| r.hits.len());
                let explain_text = exec
                    .explain_analyze
                    .as_ref()
                    .map(|ea| ea.format_tree())
                    .or_else(|| exec.explain.as_ref().map(|ep| ep.format_tree()));
                Ok(json!({
                    "query": effective_query,
                    "hit_count": hit_count,
                    "explain_text": explain_text,
                    "result": exec.result,
                    "explain": exec.explain,
                    "explain_analyze": exec.explain_analyze,
                    "fuzzy_expansions": exec.fuzzy_expansions
                }))
            }
            "hwp_rag_chunk" => {
                let core = self.resolve_core_readonly(args)?;
                let max_tokens = args
                    .get("max_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(512)
                    .max(16) as usize;
                let overlap_sentences = args
                    .get("overlap_sentences")
                    .and_then(Value::as_u64)
                    .unwrap_or(1) as usize;
                let table_format_str = args
                    .get("table_format")
                    .and_then(Value::as_str)
                    .unwrap_or("markdown");
                let table_format = parse_mcp_rag_table_format(table_format_str)?;
                let inject_breadcrumbs = args
                    .get("inject_breadcrumbs")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let include_jsonl = args.get("jsonl").and_then(Value::as_bool).unwrap_or(false);
                let opts = ChunkOptions {
                    max_tokens,
                    overlap_sentences,
                    inject_breadcrumbs,
                    table_format,
                    ..ChunkOptions::default()
                };
                let chunks = chunk_document(core.document(), &opts);
                let jsonl = if include_jsonl {
                    Some(chunks_to_jsonl(&chunks))
                } else {
                    None
                };
                Ok(json!({
                    "chunk_count": chunks.len(),
                    "chunks": chunks,
                    "jsonl": jsonl
                }))
            }
            "hwp_template_fill" => {
                let data_obj = args
                    .get("data")
                    .and_then(Value::as_object)
                    .ok_or_else(|| "Missing required 'data' object".to_string())?;
                let ctx = TemplateContext::from_json(Value::Object(data_obj.clone()))
                    .map_err(|e| e.to_string())?;
                let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(false);
                let opts = if strict {
                    TemplateOptions::strict()
                } else {
                    TemplateOptions::default()
                };
                let output = args.get("output").and_then(Value::as_str);
                let (mut doc, sid_opt) =
                    if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
                        let core = self
                            .sessions
                            .get(sid)
                            .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                        (core.document().clone(), Some(sid.to_string()))
                    } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                        (parser::parse_file(path).map_err(|e| e.to_string())?, None)
                    } else {
                        return Err("Provide either 'path' or 'session_id'".to_string());
                    };
                let report = TemplateEngine::render_with_options(&mut doc, &ctx, &opts)
                    .map_err(|e| e.to_string())?;
                let core = DocumentCore::new(doc);
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    save_core_to_path(&core, out_path).map_err(|e| e.to_string())?;
                }
                if let Some(sid) = sid_opt {
                    self.sessions.insert(sid, core);
                }
                Ok(json!({
                    "output": output,
                    "report": report
                }))
            }
            "hwp_auto_fix" => {
                let compact_styles = args
                    .get("compact_styles")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let output = args.get("output").and_then(Value::as_str);
                let (mut doc, sid_opt) =
                    if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
                        let core = self
                            .sessions
                            .get(sid)
                            .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                        (core.document().clone(), Some(sid.to_string()))
                    } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                        (parser::parse_file(path).map_err(|e| e.to_string())?, None)
                    } else {
                        return Err("Provide either 'path' or 'session_id'".to_string());
                    };
                let opts = AutoFixOptions {
                    compact_styles,
                    ..AutoFixOptions::default()
                };
                let report = auto_fix_document(&mut doc, &opts);
                let total_fixes = report.total_fixes();
                let styles_compacted = report.styles_compacted;
                let core = DocumentCore::new(doc);
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    save_core_to_path(&core, out_path).map_err(|e| e.to_string())?;
                }
                if let Some(sid) = sid_opt {
                    self.sessions.insert(sid, core);
                }
                Ok(json!({
                    "output": output,
                    "total_fixes": total_fixes,
                    "styles_compacted": styles_compacted,
                    "report": report
                }))
            }
            "hwp_forensics_audit" => {
                let path = req_str(args, "path")?;
                let profile = args
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                let cfg = match profile.trim().to_ascii_lowercase().as_str() {
                    "strict" => ForensicsConfig::strict(),
                    "recovery" | "forensic_recovery" => ForensicsConfig::forensic_recovery(),
                    "fast_triage" | "fast" => ForensicsConfig::fast_triage(),
                    _ => ForensicsConfig::default(),
                };
                let raw = std::fs::read(path).map_err(|e| e.to_string())?;
                let report = ParserForensicsEngine::new(cfg).analyze(&raw);
                serde_json::to_value(report).map_err(|e| e.to_string())
            }
            "hwp_korean_lint" => {
                let mut linter = KoreanLinter::new();
                let diagnostics = if let Some(text) = args.get("text").and_then(Value::as_str) {
                    linter.lint_text(&NodePath::body(0, 0), text)
                } else {
                    let core = self.resolve_core_readonly(args)?;
                    linter.lint_document(core.document())
                };
                Ok(json!({
                    "diagnostic_count": diagnostics.len(),
                    "diagnostics": diagnostics
                }))
            }
            "hwp_diff_documents" => {
                let file_a = req_str(args, "file_a")?;
                let file_b = req_str(args, "file_b")?;
                let include_unified = args
                    .get("include_unified")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let h2mp_out = args.get("h2mp_out").and_then(Value::as_str);
                let doc_a = parser::parse_file(file_a).map_err(|e| e.to_string())?;
                let doc_b = parser::parse_file(file_b).map_err(|e| e.to_string())?;
                let patch = diff_ast_documents(&doc_a, &doc_b);
                let mut h2mp_bytes = None;
                if let Some(out_path) = h2mp_out {
                    let encoded = encode_h2mp(&patch).map_err(|e| e.to_string())?;
                    h2mp_bytes = Some(encoded.len());
                    ensure_parent_dir(out_path)?;
                    std::fs::write(out_path, &encoded).map_err(|e| e.to_string())?;
                }
                let unified_diff = if include_unified {
                    Some(format_document_unified_diff(
                        &doc_a,
                        &doc_b,
                        &UnifiedDiffOptions::default(),
                    ))
                } else {
                    None
                };
                Ok(json!({
                    "file_a": file_a,
                    "file_b": file_b,
                    "op_count": patch.ops.len(),
                    "stats": patch.stats,
                    "h2mp_out": h2mp_out,
                    "h2mp_bytes": h2mp_bytes,
                    "unified_diff": unified_diff,
                    "patch": patch
                }))
            }
            "hwp_merge_three_way" => {
                let base_path = req_str(args, "base")?;
                let ours_path = req_str(args, "ours")?;
                let theirs_path = req_str(args, "theirs")?;
                let policy_str = args.get("policy").and_then(Value::as_str).unwrap_or("mark");
                let policy = match policy_str.trim().to_ascii_lowercase().as_str() {
                    "ours" | "prefer-ours" => AstConflictPolicy::Ours,
                    "theirs" | "prefer-theirs" => AstConflictPolicy::Theirs,
                    "mark" | "mark-inline" => AstConflictPolicy::MarkInline,
                    "fail" | "fail-on-conflict" => AstConflictPolicy::Fail,
                    other => {
                        return Err(format!(
                            "Invalid merge policy '{other}'; expected one of: ours, theirs, mark, fail"
                        ));
                    }
                };
                let base_doc = parser::parse_file(base_path).map_err(|e| e.to_string())?;
                let ours_doc = parser::parse_file(ours_path).map_err(|e| e.to_string())?;
                let theirs_doc = parser::parse_file(theirs_path).map_err(|e| e.to_string())?;
                let outcome = merge_ast_documents(&base_doc, &ours_doc, &theirs_doc, policy)
                    .map_err(|e| e.to_string())?;
                let output = args.get("output").and_then(Value::as_str);
                if let Some(out_path) = output {
                    let merged_core = DocumentCore::new(outcome.document.clone());
                    ensure_parent_dir(out_path)?;
                    save_core_to_path(&merged_core, out_path).map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "policy": policy_str,
                    "is_clean": outcome.is_clean(),
                    "conflict_count": outcome.conflicts.len(),
                    "conflicts": outcome.conflicts,
                    "stats": outcome.stats,
                    "output": output
                }))
            }
            "hwp_export_epub3" => {
                let core = self.resolve_core_readonly(args)?;
                let fixed = args.get("fixed").and_then(Value::as_bool).unwrap_or(false);
                let mode = if fixed {
                    WebPublishMode::Epub3FixedLayout
                } else {
                    WebPublishMode::Epub3Reflowable
                };
                let mut cfg = WebPublishConfig::for_mode(mode);
                if let Some(t) = args.get("title").and_then(Value::as_str) {
                    cfg = cfg.with_title(t);
                }
                if let Some(a) = args.get("author").and_then(Value::as_str) {
                    cfg = cfg.with_author(a);
                }
                let bundle = WebPublisherPro::new(cfg)
                    .publish(core.document())
                    .map_err(|e| e.to_string())?;
                let epub_bytes = bundle
                    .epub_bytes
                    .ok_or_else(|| "EPUB 3.3 publisher produced no binary archive".to_string())?;
                if let Some(output) = args.get("output").and_then(Value::as_str) {
                    ensure_parent_dir(output)?;
                    std::fs::write(output, &epub_bytes).map_err(|e| e.to_string())?;
                    Ok(json!({
                        "output": output,
                        "mode": mode,
                        "bytes": epub_bytes.len(),
                        "stats": bundle.stats,
                        "epub_report": bundle.epub_report,
                        "warnings": bundle.warnings
                    }))
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&epub_bytes);
                    Ok(json!({
                        "mode": mode,
                        "bytes": epub_bytes.len(),
                        "epub_base64": b64,
                        "stats": bundle.stats,
                        "epub_report": bundle.epub_report,
                        "warnings": bundle.warnings
                    }))
                }
            }
            "hwp_export_docx" => {
                let core = self.resolve_core_readonly(args)?;
                let bytes = interop::export_docx(core.document()).map_err(|e| e.to_string())?;
                if let Some(output) = args.get("output").and_then(Value::as_str) {
                    ensure_parent_dir(output)?;
                    std::fs::write(output, &bytes).map_err(|e| e.to_string())?;
                    Ok(json!({ "output": output, "bytes": bytes.len() }))
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    Ok(json!({ "bytes": bytes.len(), "docx_base64": b64 }))
                }
            }
            "hwp_export_odt" => {
                let core = self.resolve_core_readonly(args)?;
                let bytes = interop::export_odt(core.document()).map_err(|e| e.to_string())?;
                if let Some(output) = args.get("output").and_then(Value::as_str) {
                    ensure_parent_dir(output)?;
                    std::fs::write(output, &bytes).map_err(|e| e.to_string())?;
                    Ok(json!({ "output": output, "bytes": bytes.len() }))
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    Ok(json!({ "bytes": bytes.len(), "odt_base64": b64 }))
                }
            }
            "hwp_export_rtf" => {
                let core = self.resolve_core_readonly(args)?;
                let bytes = interop::export_rtf(core.document()).map_err(|e| e.to_string())?;
                if let Some(output) = args.get("output").and_then(Value::as_str) {
                    ensure_parent_dir(output)?;
                    std::fs::write(output, &bytes).map_err(|e| e.to_string())?;
                    Ok(json!({ "output": output, "bytes": bytes.len() }))
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    let rtf_text = String::from_utf8_lossy(&bytes).into_owned();
                    Ok(json!({
                        "bytes": bytes.len(),
                        "rtf": rtf_text,
                        "rtf_base64": b64
                    }))
                }
            }
            "hwp_export_latex" => {
                let core = self.resolve_core_readonly(args)?;
                let mut opts = LatexOptions::default();
                if let Some(cls) = args.get("document_class").and_then(Value::as_str) {
                    opts.document_class = cls.to_string();
                }
                if let Some(kotex) = args.get("use_kotex").and_then(Value::as_bool) {
                    opts.use_kotex = kotex;
                }
                if let Some(title_blk) = args.get("include_title_block").and_then(Value::as_bool) {
                    opts.include_title_block = title_blk;
                }
                let latex = interop::export_latex(core.document(), &opts);
                let output = args.get("output").and_then(Value::as_str);
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    std::fs::write(out_path, &latex).map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "output": output,
                    "bytes": latex.len(),
                    "latex": latex
                }))
            }
            "hwp_equation_convert" => {
                let input = req_str(args, "input")?;
                let from = req_str(args, "from")?;
                let to = req_str(args, "to")?;
                let inline = args.get("inline").and_then(Value::as_bool).unwrap_or(false);
                let converted = convert_equation_mcp(input, from, to, inline)?;
                Ok(json!({
                    "from": from,
                    "to": to,
                    "input": input,
                    "output": converted
                }))
            }
            "hwp_run_script" => {
                let script = req_str(args, "script")?;
                let max_fuel = args
                    .get("max_fuel")
                    .and_then(Value::as_u64)
                    .unwrap_or(1_000_000);
                let output = args.get("output").and_then(Value::as_str);
                let limits = VmLimits {
                    max_fuel,
                    ..VmLimits::default()
                };
                if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
                    let core = self
                        .sessions
                        .get_mut(sid)
                        .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                    let exec =
                        run_script_with_limits(script, core, limits).map_err(|e| e.to_string())?;
                    if let Some(out_path) = output {
                        ensure_parent_dir(out_path)?;
                        save_core_to_path(core, out_path).map_err(|e| e.to_string())?;
                    }
                    Ok(json!({
                        "session_id": sid,
                        "output": output,
                        "value": exec.value.to_json(),
                        "display": exec.value.display_string(),
                        "stdout": exec.output,
                        "stats": exec.stats,
                        "revision": core.revision()
                    }))
                } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                    let mut core =
                        DocumentCore::new(parser::parse_file(path).map_err(|e| e.to_string())?);
                    let exec = run_script_with_limits(script, &mut core, limits)
                        .map_err(|e| e.to_string())?;
                    if let Some(out_path) = output {
                        ensure_parent_dir(out_path)?;
                        save_core_to_path(&core, out_path).map_err(|e| e.to_string())?;
                    }
                    Ok(json!({
                        "input": path,
                        "output": output,
                        "value": exec.value.to_json(),
                        "display": exec.value.display_string(),
                        "stdout": exec.output,
                        "stats": exec.stats,
                        "revision": core.revision()
                    }))
                } else {
                    Err("Provide either 'path' or 'session_id'".to_string())
                }
            }
            "hwp_corpus_search" => {
                let dir = req_str(args, "dir")?;
                let query = req_str(args, "query")?;
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .max(1) as usize;
                let use_hql = args.get("hql").and_then(Value::as_bool).unwrap_or(false);
                let mut files = Vec::new();
                collect_mcp_corpus_files(Path::new(dir), &mut files).map_err(|e| e.to_string())?;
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
                if use_hql {
                    let result = index.query_hql(query).map_err(|e| e.format_pretty(query))?;
                    Ok(json!({
                        "directory": dir,
                        "indexed_files": indexed_files,
                        "skipped_files": skipped_files,
                        "mode": "hql",
                        "stats": index.stats(),
                        "result": result
                    }))
                } else {
                    let req = CorpusSearchRequest::for_query(query).with_limit(limit);
                    let response = index.search(&req);
                    Ok(json!({
                        "directory": dir,
                        "indexed_files": indexed_files,
                        "skipped_files": skipped_files,
                        "mode": "bm25f",
                        "stats": index.stats(),
                        "response": response
                    }))
                }
            }
            "hwp_visual_diff" => {
                let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(false);
                let heatmap_out = args.get("heatmap_out").and_then(Value::as_str);
                let (bytes_a, bytes_b) = if let (Some(img_a), Some(img_b)) = (
                    args.get("img_a").and_then(Value::as_str),
                    args.get("img_b").and_then(Value::as_str),
                ) {
                    (
                        std::fs::read(img_a).map_err(|e| e.to_string())?,
                        std::fs::read(img_b).map_err(|e| e.to_string())?,
                    )
                } else if let (Some(doc_a), Some(doc_b)) = (
                    args.get("doc_a").and_then(Value::as_str),
                    args.get("doc_b").and_then(Value::as_str),
                ) {
                    let page = args.get("page").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let dpi = args.get("dpi").and_then(Value::as_f64).unwrap_or(120.0) as f32;
                    let core_a =
                        DocumentCore::new(parser::parse_file(doc_a).map_err(|e| e.to_string())?);
                    let core_b =
                        DocumentCore::new(parser::parse_file(doc_b).map_err(|e| e.to_string())?);
                    let tree_a = core_a
                        .build_page_layer_tree(page)
                        .ok_or_else(|| format!("doc_a page {page} out of range"))?;
                    let tree_b = core_b
                        .build_page_layer_tree(page)
                        .ok_or_else(|| format!("doc_b page {page} out of range"))?;
                    (
                        png::render_page_png(&tree_a, dpi).map_err(|e| e.to_string())?,
                        png::render_page_png(&tree_b, dpi).map_err(|e| e.to_string())?,
                    )
                } else {
                    return Err(
                        "Provide either ('img_a', 'img_b') or ('doc_a', 'doc_b')".to_string()
                    );
                };
                let mut cfg = if strict {
                    VisualDiffConfig::strict()
                } else {
                    VisualDiffConfig::default()
                };
                if heatmap_out.is_some() {
                    cfg = cfg.with_diagnostic_outputs(vec![DiagnosticImageKind::HeatmapOverlay]);
                }
                let bundle = VisualDiffProEngine::new(cfg)
                    .compare_png_bytes(&bytes_a, &bytes_b)
                    .map_err(|e| e.to_string())?;
                if let Some(hm_path) = heatmap_out
                    && let Some(diag) = bundle.diagnostic(DiagnosticImageKind::HeatmapOverlay)
                {
                    let (hm_png, _) = diag
                        .encode_png(&PngEncodeOptions::default())
                        .map_err(|e| e.to_string())?;
                    ensure_parent_dir(hm_path)?;
                    std::fs::write(hm_path, hm_png).map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "passed": bundle.report.verdict.is_pass(),
                    "summary_en": bundle.report.summary_en(),
                    "summary_ko": bundle.report.summary_ko(),
                    "heatmap_out": heatmap_out,
                    "report": bundle.report
                }))
            }
            "hwp_cfb_defrag" => {
                let path = req_str(args, "path")?;
                let output = args.get("output").and_then(Value::as_str);
                let mini_cutoff = args
                    .get("mini_cutoff")
                    .and_then(Value::as_u64)
                    .unwrap_or(4096) as u32;
                let raw = std::fs::read(path).map_err(|e| e.to_string())?;
                let opts = CfbDefragOptions {
                    mini_cutoff,
                    ..CfbDefragOptions::default()
                };
                let defrag = defragment_cfb_with_options(&raw, &opts).map_err(|e| e.to_string())?;
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    std::fs::write(out_path, &defrag.bytes).map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "input": path,
                    "output": output,
                    "report": defrag.report
                }))
            }
            "hwp_canonicalize" => {
                let normalize_unicode_nfc = args
                    .get("normalize_unicode_nfc")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let output = args.get("output").and_then(Value::as_str);
                let (mut doc, sid_opt) =
                    if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
                        let core = self
                            .sessions
                            .get(sid)
                            .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                        (core.document().clone(), Some(sid.to_string()))
                    } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                        (parser::parse_file(path).map_err(|e| e.to_string())?, None)
                    } else {
                        return Err("Provide either 'path' or 'session_id'".to_string());
                    };
                let cfg = CanonicalizeConfig {
                    normalize_unicode_nfc,
                    ..CanonicalizeConfig::default()
                };
                let report =
                    canonicalize_document_with_config(&mut doc, &cfg).map_err(|e| e.to_string())?;
                let is_already_canonical = report.is_already_canonical();
                let total_styles_removed = report.total_styles_removed();
                let core = DocumentCore::new(doc);
                if let Some(out_path) = output {
                    ensure_parent_dir(out_path)?;
                    save_core_to_path(&core, out_path).map_err(|e| e.to_string())?;
                }
                if let Some(sid) = sid_opt {
                    self.sessions.insert(sid, core);
                }
                Ok(json!({
                    "output": output,
                    "is_already_canonical": is_already_canonical,
                    "total_styles_removed": total_styles_removed,
                    "report": report
                }))
            }
            "hwp_pdf_preflight" => {
                let path = req_str(args, "path")?;
                let standard_str = args
                    .get("standard")
                    .and_then(Value::as_str)
                    .unwrap_or("pdfx4");
                let mut cfg = match standard_str.trim().to_ascii_lowercase().as_str() {
                    "pdfx4" | "pdf/x-4" => PrintProductionConfig::pdfx4_default(),
                    "pdfx1a" | "pdf/x-1a" => {
                        let mut c = PrintProductionConfig::pdfx4_default();
                        c.standard = PdfPrintStandard::PdfX1a2001;
                        c
                    }
                    "pdfa2b" | "pdf/a-2b" => PrintProductionConfig::pdfa2b_pdfua1_default(),
                    "pdfa3b" | "pdf/a-3b" => {
                        let mut c = PrintProductionConfig::pdfa2b_pdfua1_default();
                        c.standard = PdfPrintStandard::PdfA3b;
                        c
                    }
                    "pdfua1" | "pdf/ua-1" => {
                        let mut c = PrintProductionConfig::pdfa2b_pdfua1_default();
                        c.standard = PdfPrintStandard::PdfUa1;
                        c.enforce_pdfua1 = true;
                        c
                    }
                    "pdf20" | "pdf-2.0" => PrintProductionConfig {
                        standard: PdfPrintStandard::Pdf20,
                        ..Default::default()
                    },
                    other => {
                        return Err(format!(
                            "Invalid PDF preflight standard '{other}'; expected one of: pdfx4, pdfx1a, pdfa2b, pdfa3b, pdfua1, pdf20"
                        ));
                    }
                };
                if standard_str.eq_ignore_ascii_case("pdfa2b")
                    || standard_str.eq_ignore_ascii_case("pdf/a-2b")
                {
                    cfg.enforce_pdfua1 = false;
                }
                let raw = std::fs::read(path).map_err(|e| e.to_string())?;
                let report = PdfPrintProEngine::new(cfg)
                    .preflight_pdf(&raw)
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "path": path,
                    "standard": standard_str,
                    "is_compliant": report.is_compliant(),
                    "error_count": report.error_count(),
                    "report": report
                }))
            }
            "hwp_forms_extract" => {
                let fmt = args
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("json")
                    .trim()
                    .to_ascii_lowercase();
                let runtime = if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
                    let core = self
                        .sessions
                        .get(sid)
                        .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                    FormRuntime::from_document(core.document())
                } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                    if let Ok(lossless) = parse_lossless_file(path) {
                        FormRuntime::from_lossless(&lossless)
                    } else {
                        let doc = parser::parse_file(path).map_err(|e| e.to_string())?;
                        FormRuntime::from_document(&doc)
                    }
                } else {
                    return Err("Provide either 'path' or 'session_id'".to_string());
                };
                let fields: Vec<_> = runtime.fields().cloned().collect();
                let data_val = match fmt.as_str() {
                    "xfdf" => {
                        let xml = export_runtime_xfdf(&runtime).map_err(|e| e.to_string())?;
                        Value::String(xml)
                    }
                    "json" => {
                        let json_str = export_runtime_json(&runtime).map_err(|e| e.to_string())?;
                        serde_json::from_str(&json_str).map_err(|e| e.to_string())?
                    }
                    other => {
                        return Err(format!(
                            "Invalid forms format '{other}'; expected 'json' or 'xfdf'"
                        ));
                    }
                };
                Ok(json!({
                    "field_count": fields.len(),
                    "fields": fields,
                    "format": fmt,
                    "data": data_val
                }))
            }
            "hwp_forms_fill" => {
                let flatten = args
                    .get("flatten")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let output = args.get("output").and_then(Value::as_str);
                let json_payload = args
                    .get("data")
                    .and_then(Value::as_object)
                    .map(|obj| serde_json::to_string(obj).unwrap_or_else(|_| "{}".to_string()));
                let xfdf_payload = args.get("xfdf").and_then(Value::as_str);
                if json_payload.is_none() && xfdf_payload.is_none() {
                    return Err(
                        "Provide either 'data' (JSON object) or 'xfdf' (XML string)".to_string()
                    );
                }

                if let Some(sid) = args.get("session_id").and_then(Value::as_str) {
                    let core = self
                        .sessions
                        .get(sid)
                        .ok_or_else(|| format!("Unknown session_id: {sid}"))?;
                    let mut doc = core.document().clone();
                    let report = if let Some(ref json_str) = json_payload {
                        import_form_json(&mut doc, json_str).map_err(|e| e.to_string())?
                    } else {
                        import_xfdf(&mut doc, xfdf_payload.unwrap_or_default())
                            .map_err(|e| e.to_string())?
                    };
                    let flatten_report = if flatten {
                        let rt = FormRuntime::from_document(&doc);
                        Some(flatten_forms(&mut doc, &rt, &FlattenOptions::default()))
                    } else {
                        None
                    };
                    let new_core = DocumentCore::new(doc);
                    if let Some(out_path) = output {
                        ensure_parent_dir(out_path)?;
                        save_core_to_path(&new_core, out_path).map_err(|e| e.to_string())?;
                    }
                    self.sessions.insert(sid.to_string(), new_core);
                    Ok(json!({
                        "session_id": sid,
                        "output": output,
                        "report": report,
                        "flatten_report": flatten_report
                    }))
                } else if let Some(path) = args.get("path").and_then(Value::as_str) {
                    if let Ok(mut lossless) = parse_lossless_file(path) {
                        let report = if let Some(ref json_str) = json_payload {
                            import_lossless_form_json(&mut lossless, json_str)
                                .map_err(|e| e.to_string())?
                        } else {
                            import_lossless_xfdf(&mut lossless, xfdf_payload.unwrap_or_default())
                                .map_err(|e| e.to_string())?
                        };
                        let flatten_report = if flatten {
                            let rt = FormRuntime::from_lossless(&lossless);
                            Some(flatten_lossless_forms(
                                &mut lossless,
                                &rt,
                                &FlattenOptions::default(),
                            ))
                        } else {
                            None
                        };
                        if let Some(out_path) = output {
                            ensure_parent_dir(out_path)?;
                            save_lossless_to_path(&lossless, out_path)
                                .map_err(|e| e.to_string())?;
                        }
                        Ok(json!({
                            "input": path,
                            "output": output,
                            "lossless": true,
                            "report": report,
                            "flatten_report": flatten_report
                        }))
                    } else {
                        let mut doc = parser::parse_file(path).map_err(|e| e.to_string())?;
                        let report = if let Some(ref json_str) = json_payload {
                            import_form_json(&mut doc, json_str).map_err(|e| e.to_string())?
                        } else {
                            import_xfdf(&mut doc, xfdf_payload.unwrap_or_default())
                                .map_err(|e| e.to_string())?
                        };
                        let flatten_report = if flatten {
                            let rt = FormRuntime::from_document(&doc);
                            Some(flatten_forms(&mut doc, &rt, &FlattenOptions::default()))
                        } else {
                            None
                        };
                        if let Some(out_path) = output {
                            ensure_parent_dir(out_path)?;
                            let core = DocumentCore::new(doc);
                            save_core_to_path(&core, out_path).map_err(|e| e.to_string())?;
                        }
                        Ok(json!({
                            "input": path,
                            "output": output,
                            "lossless": false,
                            "report": report,
                            "flatten_report": flatten_report
                        }))
                    }
                } else {
                    Err("Provide either 'path' or 'session_id'".to_string())
                }
            }
            other => Err(format!("Unknown tool: {other}")),
        }
    }

    pub fn serve_stdio(&mut self) -> Result<()> {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        for line in stdin.lock().lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(resp) = self.handle_line(&line) {
                writeln!(out, "{resp}")?;
                out.flush()?;
            }
        }
        Ok(())
    }
}

/// Maps CLI/MCP/WASM validation profile names to [`ValidationProfile`].
pub fn parse_validation_profile(name: &str) -> ValidationProfile {
    match name.trim().to_ascii_lowercase().as_str() {
        "public-official" | "public" | "gov" => ValidationProfile::public_official(),
        "accessibility" | "a11y" | "wcag" => ValidationProfile::accessibility(),
        "comprehensive" | "all" | "full" => ValidationProfile::comprehensive(),
        _ => ValidationProfile::default_structural(),
    }
}

/// Maps CLI/MCP merge policy strings to [`ConflictPolicy`].
pub fn parse_conflict_policy(name: &str) -> std::result::Result<ConflictPolicy, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "fail" | "fail-on-conflict" | "failonconflict" => Ok(ConflictPolicy::FailOnConflict),
        "ours" | "prefer-ours" | "preferours" => Ok(ConflictPolicy::PreferOurs),
        "theirs" | "prefer-theirs" | "prefertheirs" => Ok(ConflictPolicy::PreferTheirs),
        "mark" | "mark-inline" | "markinline" => Ok(ConflictPolicy::MarkInline),
        other => Err(format!(
            "Invalid merge policy '{other}'; expected one of: fail, ours, theirs, mark"
        )),
    }
}

fn build_query_expr_from_json(args: &Value) -> std::result::Result<QueryExpr, String> {
    if let Some(raw_q) = args.get("query")
        && !raw_q.is_null()
    {
        return serde_json::from_value(raw_q.clone())
            .map_err(|e| format!("Invalid QueryExpr JSON: {e}"));
    }

    let mut preds = Vec::new();
    if let Some(c) = args.get("contains").and_then(Value::as_str) {
        preds.push(QueryExpr::TextContains(c.to_string()));
    }
    if let Some(tok) = args.get("token").and_then(Value::as_str) {
        preds.push(QueryExpr::ExactToken(tok.to_string()));
    }
    if let Some(re) = args.get("regex").and_then(Value::as_str) {
        preds.push(QueryExpr::RegexMatch(re.to_string()));
    }
    if let Some(arr) = args.get("phrase").and_then(Value::as_array) {
        let terms: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        if !terms.is_empty() {
            preds.push(QueryExpr::PhraseMatch(terms));
        }
    }
    if let (Some(fname), Some(fval)) = (
        args.get("field_name").and_then(Value::as_str),
        args.get("field_value").and_then(Value::as_str),
    ) {
        preds.push(QueryExpr::FieldEquals {
            name: fname.to_string(),
            value: fval.to_string(),
        });
    }
    if let Some(sec) = args.get("section").and_then(Value::as_u64) {
        preds.push(QueryExpr::InSection(sec as usize));
    }
    if args
        .get("in_table")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        preds.push(QueryExpr::InTable);
    }
    if args
        .get("has_equation")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        preds.push(QueryExpr::HasEquation);
    }
    if let Some(page) = args.get("on_page").and_then(Value::as_u64) {
        preds.push(QueryExpr::OnPage(page as usize));
    }

    let bold = args.get("bold").and_then(Value::as_bool);
    let italic = args.get("italic").and_then(Value::as_bool);
    let font_name = args
        .get("font")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    if bold.is_some() || italic.is_some() || font_name.is_some() {
        preds.push(QueryExpr::StyleMatches(StyleFilter {
            bold,
            italic,
            font_name,
            ..StyleFilter::default()
        }));
    }

    if preds.is_empty() {
        return Err(
            "No query predicate supplied (pass 'query' JSON or filters like contains/token/regex/bold/font)"
                .to_string(),
        );
    }
    if preds.len() == 1 {
        Ok(preds.remove(0))
    } else {
        Ok(QueryExpr::And(preds))
    }
}

fn collect_tables(doc: &Document) -> Vec<&Table> {
    let mut out = Vec::new();
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            collect_tables_in_para(para, &mut out);
        }
    }
    out
}

fn collect_tables_in_para<'a>(para: &'a Paragraph, out: &mut Vec<&'a Table>) {
    for run in &para.runs {
        if let Some(InlineControl::Table(tbl)) = &run.control {
            out.push(tbl.as_ref());
            for row in &tbl.rows {
                for cell in &row.cells {
                    for cp in &cell.paragraphs {
                        collect_tables_in_para(cp, out);
                    }
                }
            }
        }
    }
}

fn collect_charts_in_paragraph(
    para: &Paragraph,
    section: usize,
    paragraph: usize,
    include_svg: bool,
    out: &mut Vec<Value>,
) {
    for run in &para.runs {
        match &run.control {
            Some(InlineControl::Chart(chart)) => {
                let w = chart.width.to_px().max(240.0);
                let h = chart.height.to_px().max(160.0);
                let rendered_svg = if include_svg {
                    let ops = render_chart_ops(chart, 0.0, 0.0, w, h);
                    Some(paint_ops_to_svg(&ops, w, h))
                } else {
                    None
                };
                out.push(json!({
                    "section": section,
                    "paragraph": paragraph,
                    "title": chart.title,
                    "kind": chart.kind,
                    "categories": chart.categories,
                    "series": chart.series,
                    "width_px": w,
                    "height_px": h,
                    "svg": rendered_svg
                }));
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            collect_charts_in_paragraph(cp, section, paragraph, include_svg, out);
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for cp in &tb.paragraphs {
                    collect_charts_in_paragraph(cp, section, paragraph, include_svg, out);
                }
            }
            _ => {}
        }
    }
}

fn ensure_parent_dir(output: &str) -> std::result::Result<(), String> {
    if let Some(parent) = std::path::Path::new(output).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn req_str<'a>(args: &'a Value, key: &str) -> std::result::Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Missing required string parameter '{key}'"))
}

pub fn save_core_to_path(core: &DocumentCore, output: &str) -> Result<()> {
    let lower = output.to_lowercase();
    if lower.ends_with(".hwpx") {
        let bytes = core.export_hwpx()?;
        std::fs::write(output, bytes)?;
    } else if lower.ends_with(".hml") {
        let xml = core.export_hml(false)?;
        std::fs::write(output, xml)?;
    } else if lower.ends_with(".hwp3") {
        let bytes = serializer::serialize_hwp3(core.document())?;
        std::fs::write(output, bytes)?;
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        let html =
            render_document_to_semantic_html(core.document(), &SemanticHtmlOptions::default())?;
        std::fs::write(output, html)?;
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        let md = serializer::serialize_markdown(core.document())?;
        std::fs::write(output, md)?;
    } else if lower.ends_with(".dl") || lower.ends_with(".doclang") {
        let dl = export_doclang(core.document());
        std::fs::write(output, dl)?;
    } else if lower.ends_with(".hwp") || !lower.contains('.') {
        let bytes = core.export_hwp5()?;
        std::fs::write(output, bytes)?;
    } else {
        // Default to HWP 5.0 for compatibility with arbitrary output filenames.
        let bytes = core
            .export_hwp5()
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Failed exporting '{output}': {e}")))?;
        std::fs::write(output, bytes)?;
    }
    Ok(())
}

fn parse_mcp_rag_table_format(name: &str) -> std::result::Result<LinearizeFormat, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "otsl" => Ok(LinearizeFormat::Otsl),
        "markdown" | "md" => Ok(LinearizeFormat::Markdown),
        "html" => Ok(LinearizeFormat::Html),
        "json" | "json-records" | "json_records" => Ok(LinearizeFormat::JsonRecords),
        "triples" | "kv" | "key-value-triples" | "key_value_triples" => {
            Ok(LinearizeFormat::KeyValueTriples)
        }
        "korean" | "natural-korean" | "natural_korean" => Ok(LinearizeFormat::NaturalKorean),
        other => Err(format!(
            "Unsupported table_format '{other}'; expected one of: otsl, markdown, html, json_records, key_value_triples, natural_korean"
        )),
    }
}

fn convert_equation_mcp(
    input: &str,
    from: &str,
    to: &str,
    inline: bool,
) -> std::result::Result<String, String> {
    let ast = match from.trim().to_ascii_lowercase().as_str() {
        "eqedit" | "hancom" => parse_equation(input),
        "latex" | "tex" => latex_to_ast(input),
        "mathml" => mathml_to_ast(input).map_err(|e| e.to_string())?,
        "omml" => omml_to_ast(input).map_err(|e| e.to_string())?,
        "typst" => parse_math_syntax(input, MathSyntaxFormat::Typst).map_err(|e| e.to_string())?,
        "asciimath" => {
            parse_math_syntax(input, MathSyntaxFormat::AsciiMath).map_err(|e| e.to_string())?
        }
        "sympy" | "python" => {
            parse_math_syntax(input, MathSyntaxFormat::SymPy).map_err(|e| e.to_string())?
        }
        other => {
            return Err(format!(
                "Unsupported source equation syntax '{other}'; expected one of: eqedit, latex, mathml, omml, typst, asciimath, sympy"
            ));
        }
    };
    let normalized = normalize_eq_ast(&ast);
    let sympy_cfg = SymPyConfig::default();
    let out = match to.trim().to_ascii_lowercase().as_str() {
        "eqedit" | "hancom" => ast_to_eqedit(&normalized),
        "latex" | "tex" => ast_to_latex(&normalized),
        "mathml" => ast_to_mathml(
            &normalized,
            if inline {
                MathDisplayMode::Inline
            } else {
                MathDisplayMode::Block
            },
        ),
        "typst" => emit_math_syntax(&normalized, MathSyntaxFormat::Typst, &sympy_cfg),
        "asciimath" => emit_math_syntax(&normalized, MathSyntaxFormat::AsciiMath, &sympy_cfg),
        "sympy" | "python" => emit_math_syntax(&normalized, MathSyntaxFormat::SymPy, &sympy_cfg),
        other => {
            return Err(format!(
                "Unsupported target equation syntax '{other}'; expected one of: eqedit, latex, mathml, typst, asciimath, sympy"
            ));
        }
    };
    Ok(out)
}

fn collect_mcp_corpus_files(path: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let is_doc = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "hwp" | "hwpx" | "hml"))
    };
    if path.is_file() {
        if is_doc(path) {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let p = entry.path();
        let ftype = entry.file_type()?;
        if ftype.is_dir() {
            collect_mcp_corpus_files(&p, out)?;
        } else if ftype.is_file() && is_doc(&p) {
            out.push(p);
        }
    }
    Ok(())
}

fn parse_lossless_file(path: &str) -> std::result::Result<DocumentLossless, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    match parser::detect_format(&bytes) {
        Some(DocumentFormat::Hwp5) => {
            parser::hwp5::parse_hwp5_lossless(&bytes).map_err(|e| e.to_string())
        }
        Some(DocumentFormat::Hwpx) => {
            parser::hwpx::parse_hwpx_lossless(&bytes, None).map_err(|e| e.to_string())
        }
        Some(DocumentFormat::Hml) => {
            let xml = std::str::from_utf8(&bytes)
                .map_err(|e| format!("HML file is not valid UTF-8: {e}"))?;
            parser::hml::parse_hml_lossless(xml).map_err(|e| e.to_string())
        }
        Some(DocumentFormat::Hwp3) => {
            parser::hwp3::parse_hwp3_lossless(&bytes, None).map_err(|e| e.to_string())
        }
        _ => Err("Unsupported or unrecognized format for lossless parsing".to_string()),
    }
}

fn save_lossless_to_path(lossless: &DocumentLossless, output: &str) -> Result<()> {
    let lower = output.to_lowercase();
    let format = if lower.ends_with(".hwpx") {
        SerializeFormat::Hwpx
    } else if lower.ends_with(".hml") {
        SerializeFormat::Hml
    } else if lower.ends_with(".hwp3") {
        SerializeFormat::Hwp3
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        SerializeFormat::HtmlSemantic
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        SerializeFormat::Markdown
    } else {
        SerializeFormat::Hwp5
    };
    let opts = SerializeOptions {
        format,
        ..SerializeOptions::default()
    };
    let bytes = serializer::serialize_document_lossless(lossless, &opts)?;
    std::fs::write(output, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_core::DocumentBuilder;

    fn call_tool(srv: &mut McpServer, id: u64, name: &str, arguments: Value) -> Value {
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        });
        let resp: Value =
            serde_json::from_str(&srv.handle_line(&req.to_string()).unwrap()).unwrap();
        assert!(
            resp["result"].get("isError").is_none(),
            "tool {name} returned error: {resp}"
        );
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn mcp_has_35_tools_including_hwp_import_pdf_and_wave8_deep_tools() {
        let tools = McpServer::tool_definitions();
        let arr = tools.as_array().unwrap();
        assert!(arr.len() >= 55, "expected >= 55 tools, got {}", arr.len());
        assert_eq!(arr.len(), 57);

        let expected = [
            "hwp_info",
            "hwp_search",
            "hwp_fill_fields",
            "hwp_validate",
            "hwp_to_markdown",
            "hwp_to_html",
            "hwp_export_svg",
            "hwp_export_png",
            "hwp_export_pdf",
            "hwp_import_pdf",
            "hwp_open",
            "hwp_doc_info",
            "hwp_doc_search",
            "hwp_doc_edit",
            "hwp_doc_fill_fields",
            "hwp_doc_recalc",
            "hwp_doc_hwpctl",
            "hwp_doc_save",
            "hwp_doc_close",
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
        ];
        for name in expected {
            assert!(
                arr.iter().any(|t| t["name"] == name),
                "missing MCP tool: {name}"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("input.pdf");
        let hwpx_out = dir.path().join("imported.hwpx");

        let core = DocumentBuilder::new()
            .title("MCP PDF Import")
            .paragraph("Clean-room MCP PDF roundtrip content.")
            .build_core();
        let tree0 = core.build_page_layer_tree(0).unwrap();
        let pdf_bytes = pdf::render_pdf_bytes_with_options(&[tree0], false);
        std::fs::write(&pdf_path, pdf_bytes).unwrap();

        let mut srv = McpServer::new();
        let payload = call_tool(
            &mut srv,
            99,
            "hwp_import_pdf",
            json!({
                "path": pdf_path.to_string_lossy(),
                "output": hwpx_out.to_string_lossy(),
                "profile": "editable",
                "max_pages": 5
            }),
        );
        assert_eq!(payload["stats"]["imported_pages"], 1);
        assert!(hwpx_out.exists());

        // Exercise doclang compile -> session -> export HTML/MD/OTSL/scan_threats/explain_query/a11y/hit_test/inspect_lossless
        let compiled_hwp = dir.path().join("compiled.hwp");
        let compiled = call_tool(
            &mut srv,
            100,
            "hwp_doclang_compile",
            json!({
                "source": "# Report\n\nContact test@example.com for details.\n\n| Item | Qty |\n| --- | --- |\n| Pen | 10 |\n| Book | 20 |\n",
                "output": compiled_hwp.to_string_lossy(),
                "open_session": true
            }),
        );
        let sid = compiled["session_id"].as_str().unwrap().to_string();
        assert!(compiled_hwp.exists());

        let otsl = call_tool(
            &mut srv,
            101,
            "hwp_export_otsl",
            json!({ "session_id": sid }),
        );
        assert_eq!(otsl["table_count"], 1);

        let html_fixed = call_tool(
            &mut srv,
            102,
            "hwp_export_html",
            json!({ "session_id": sid, "mode": "fixed" }),
        );
        assert!(
            html_fixed["html"]
                .as_str()
                .unwrap()
                .contains("<!DOCTYPE html>")
        );

        let threats = call_tool(
            &mut srv,
            103,
            "hwp_scan_threats",
            json!({ "session_id": sid }),
        );
        assert!(!threats["piiMatches"].as_array().unwrap().is_empty());

        let explain = call_tool(
            &mut srv,
            104,
            "hwp_explain_query",
            json!({ "session_id": sid, "contains": "Contact" }),
        );
        assert!(
            explain["explain_text"]
                .as_str()
                .unwrap()
                .contains("EXPLAIN PLAN")
        );

        let a11y = call_tool(
            &mut srv,
            105,
            "hwp_validate_accessibility",
            json!({ "session_id": sid }),
        );
        assert_eq!(a11y["profile"], "accessibility");

        let eval = call_tool(
            &mut srv,
            106,
            "hwp_table_formula_eval",
            json!({ "session_id": sid, "table_index": 0, "row": 2, "col": 1, "formula": "=SUM(B2:B3)" }),
        );
        assert_eq!(eval["display"], "30");

        let lossless = call_tool(
            &mut srv,
            107,
            "hwp_inspect_lossless",
            json!({ "path": compiled_hwp.to_string_lossy() }),
        );
        assert_eq!(lossless["original_format"], "Hwp5");
    }

    #[test]
    fn mcp_tools_list_returns_55_plus_and_exercises_campaign2_handlers() {
        let mut srv = McpServer::new();

        // 1. Verify JSON-RPC `tools/list` returns >= 55 unique tools including all 22 Campaign 2 tools.
        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        });
        let list_resp: Value =
            serde_json::from_str(&srv.handle_line(&list_req.to_string()).unwrap()).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert!(
            tools.len() >= 55,
            "expected tools/list >= 55, got {}",
            tools.len()
        );
        assert_eq!(tools.len(), 57);

        let mut unique_names = std::collections::HashSet::new();
        for t in tools {
            let name = t["name"].as_str().unwrap();
            assert!(unique_names.insert(name), "duplicate MCP tool name: {name}");
        }

        let campaign2_expected = [
            "hwp_hql_query",
            "hwp_rag_chunk",
            "hwp_template_fill",
            "hwp_auto_fix",
            "hwp_forensics_audit",
            "hwp_korean_lint",
            "hwp_diff_documents",
            "hwp_merge_three_way",
            "hwp_export_epub3",
            "hwp_export_docx",
            "hwp_export_odt",
            "hwp_export_rtf",
            "hwp_export_latex",
            "hwp_equation_convert",
            "hwp_run_script",
            "hwp_corpus_search",
            "hwp_visual_diff",
            "hwp_cfb_defrag",
            "hwp_canonicalize",
            "hwp_pdf_preflight",
            "hwp_forms_extract",
            "hwp_forms_fill",
        ];
        for name in campaign2_expected {
            assert!(
                unique_names.contains(name),
                "missing Campaign 2 MCP tool: {name}"
            );
        }

        let dir = tempfile::tempdir().unwrap();

        // Prepare sample documents in temp dir.
        let demo_hwp = dir.path().join("demo.hwp");
        let demo_bytes = serializer::serialize_hwp5(&Document::sample_demo()).unwrap();
        std::fs::write(&demo_hwp, &demo_bytes).unwrap();

        let base_doc = DocumentBuilder::new()
            .title("Contract")
            .paragraph("Article 1: Baseline agreement terms.")
            .paragraph("Article 2: Payment due in 30 days.")
            .build();
        let ours_doc = DocumentBuilder::new()
            .title("Contract")
            .paragraph("Article 1: Updated agreement terms by Legal.")
            .paragraph("Article 2: Payment due in 30 days.")
            .build();
        let theirs_doc = DocumentBuilder::new()
            .title("Contract")
            .paragraph("Article 1: Baseline agreement terms.")
            .paragraph("Article 2: Payment due in 15 days.")
            .build();

        let base_path = dir.path().join("base.hwpx");
        let ours_path = dir.path().join("ours.hwpx");
        let theirs_path = dir.path().join("theirs.hwpx");
        std::fs::write(&base_path, serializer::serialize_hwpx(&base_doc).unwrap()).unwrap();
        std::fs::write(&ours_path, serializer::serialize_hwpx(&ours_doc).unwrap()).unwrap();
        std::fs::write(
            &theirs_path,
            serializer::serialize_hwpx(&theirs_doc).unwrap(),
        )
        .unwrap();

        // 2. hwp_hql_query
        let hql = call_tool(
            &mut srv,
            2,
            "hwp_hql_query",
            json!({
                "path": ours_path.to_string_lossy(),
                "query": "text ~ \"Legal\"",
                "explain": true
            }),
        );
        assert_eq!(hql["hit_count"], 1);
        assert!(hql["explain_text"].as_str().unwrap().contains("EXPLAIN"));

        // 3. hwp_rag_chunk
        let rag = call_tool(
            &mut srv,
            3,
            "hwp_rag_chunk",
            json!({
                "path": demo_hwp.to_string_lossy(),
                "max_tokens": 256,
                "table_format": "otsl",
                "jsonl": true
            }),
        );
        assert!(rag["chunk_count"].as_u64().unwrap() >= 1);
        assert!(!rag["jsonl"].as_str().unwrap().is_empty());

        // 4. hwp_template_fill
        let tpl_doc = DocumentBuilder::new()
            .title("Invoice")
            .paragraph("Customer: {{customer}}, Total: {{amount | comma}}")
            .build();
        let tpl_path = dir.path().join("tpl.hwpx");
        let tpl_out = dir.path().join("tpl_filled.hwpx");
        std::fs::write(&tpl_path, serializer::serialize_hwpx(&tpl_doc).unwrap()).unwrap();
        let tpl = call_tool(
            &mut srv,
            4,
            "hwp_template_fill",
            json!({
                "path": tpl_path.to_string_lossy(),
                "data": { "customer": "Acme Korea", "amount": 1250000 },
                "output": tpl_out.to_string_lossy()
            }),
        );
        assert!(tpl["report"]["variablesBound"].as_u64().unwrap() >= 2);
        assert!(tpl_out.exists());

        // 5. hwp_auto_fix
        let fixed_out = dir.path().join("autofixed.hwpx");
        let autofix = call_tool(
            &mut srv,
            5,
            "hwp_auto_fix",
            json!({
                "path": demo_hwp.to_string_lossy(),
                "output": fixed_out.to_string_lossy()
            }),
        );
        assert!(autofix["report"].is_object());
        assert!(fixed_out.exists());

        // 6. hwp_forensics_audit
        let forensics = call_tool(
            &mut srv,
            6,
            "hwp_forensics_audit",
            json!({
                "path": demo_hwp.to_string_lossy(),
                "profile": "default"
            }),
        );
        assert_eq!(forensics["sha256_hex"].as_str().unwrap().len(), 64);
        assert!(forensics["risk_summary"].is_object());

        // 7. hwp_korean_lint
        let lint = call_tool(
            &mut srv,
            7,
            "hwp_korean_lint",
            json!({ "text": "이렇게 되요. 이미 됬다." }),
        );
        assert!(lint["diagnostic_count"].as_u64().unwrap() >= 2);

        // 8. hwp_diff_documents + H2MP binary output
        let h2mp_path = dir.path().join("diff.h2mp");
        let diff = call_tool(
            &mut srv,
            8,
            "hwp_diff_documents",
            json!({
                "file_a": base_path.to_string_lossy(),
                "file_b": ours_path.to_string_lossy(),
                "h2mp_out": h2mp_path.to_string_lossy()
            }),
        );
        assert!(diff["op_count"].as_u64().unwrap() >= 1);
        assert!(std::fs::read(&h2mp_path).unwrap().starts_with(b"H2MP"));

        // 9. hwp_merge_three_way
        let merged_out = dir.path().join("merged.hwpx");
        let merged = call_tool(
            &mut srv,
            9,
            "hwp_merge_three_way",
            json!({
                "base": base_path.to_string_lossy(),
                "ours": ours_path.to_string_lossy(),
                "theirs": theirs_path.to_string_lossy(),
                "policy": "mark",
                "output": merged_out.to_string_lossy()
            }),
        );
        assert_eq!(merged["is_clean"], true);
        assert!(merged_out.exists());

        // 10. hwp_export_epub3 + docx + odt + rtf + latex
        let epub_out = dir.path().join("out.epub");
        let epub = call_tool(
            &mut srv,
            10,
            "hwp_export_epub3",
            json!({
                "path": demo_hwp.to_string_lossy(),
                "output": epub_out.to_string_lossy()
            }),
        );
        assert!(epub["bytes"].as_u64().unwrap() > 100);
        assert!(std::fs::read(&epub_out).unwrap().starts_with(b"PK"));

        let docx = call_tool(
            &mut srv,
            11,
            "hwp_export_docx",
            json!({ "path": demo_hwp.to_string_lossy() }),
        );
        assert!(docx["bytes"].as_u64().unwrap() > 100);

        let odt = call_tool(
            &mut srv,
            12,
            "hwp_export_odt",
            json!({ "path": demo_hwp.to_string_lossy() }),
        );
        assert!(odt["bytes"].as_u64().unwrap() > 100);

        let rtf = call_tool(
            &mut srv,
            13,
            "hwp_export_rtf",
            json!({ "path": demo_hwp.to_string_lossy() }),
        );
        assert!(rtf["rtf"].as_str().unwrap().starts_with("{\\rtf1"));

        let latex = call_tool(
            &mut srv,
            14,
            "hwp_export_latex",
            json!({ "path": demo_hwp.to_string_lossy() }),
        );
        assert!(latex["latex"].as_str().unwrap().contains("\\documentclass"));

        // 11. hwp_equation_convert across EqEdit / LaTeX / MathML / Typst / SymPy
        let eq_latex = call_tool(
            &mut srv,
            15,
            "hwp_equation_convert",
            json!({ "input": "{a+b} OVER {c}", "from": "eqedit", "to": "latex" }),
        );
        assert!(eq_latex["output"].as_str().unwrap().contains("\\frac"));

        let eq_mathml = call_tool(
            &mut srv,
            16,
            "hwp_equation_convert",
            json!({ "input": "{a+b} OVER {c}", "from": "eqedit", "to": "mathml" }),
        );
        assert!(eq_mathml["output"].as_str().unwrap().contains("<mfrac>"));

        let eq_typst = call_tool(
            &mut srv,
            17,
            "hwp_equation_convert",
            json!({ "input": "{a+b} OVER {c}", "from": "eqedit", "to": "typst" }),
        );
        assert!(!eq_typst["output"].as_str().unwrap().is_empty());

        let eq_sympy = call_tool(
            &mut srv,
            18,
            "hwp_equation_convert",
            json!({ "input": "SQRT {x}", "from": "eqedit", "to": "sympy" }),
        );
        assert!(eq_sympy["output"].as_str().unwrap().contains("sqrt"));

        // 12. hwp_run_script
        let script_res = call_tool(
            &mut srv,
            19,
            "hwp_run_script",
            json!({
                "path": demo_hwp.to_string_lossy(),
                "script": "1 + 2 * 3",
                "max_fuel": 10000
            }),
        );
        assert_eq!(script_res["value"], 7);

        // 13. hwp_corpus_search
        let corpus = call_tool(
            &mut srv,
            20,
            "hwp_corpus_search",
            json!({
                "dir": dir.path().to_string_lossy(),
                "query": "Legal",
                "limit": 5
            }),
        );
        assert!(corpus["indexed_files"].as_u64().unwrap() >= 3);
        assert!(corpus["response"]["total_hits"].as_u64().unwrap() >= 1);

        // 14. hwp_visual_diff
        let vdiff = call_tool(
            &mut srv,
            21,
            "hwp_visual_diff",
            json!({
                "doc_a": base_path.to_string_lossy(),
                "doc_b": base_path.to_string_lossy(),
                "page": 0,
                "dpi": 72.0
            }),
        );
        assert_eq!(vdiff["passed"], true);
        assert!(vdiff["report"]["ssim"].as_f64().unwrap() > 0.99);

        // 15. hwp_cfb_defrag
        let defrag_out = dir.path().join("defrag.hwp");
        let defrag = call_tool(
            &mut srv,
            22,
            "hwp_cfb_defrag",
            json!({
                "path": demo_hwp.to_string_lossy(),
                "output": defrag_out.to_string_lossy()
            }),
        );
        assert_eq!(defrag["report"]["stream_parity_verified"], true);
        assert_eq!(defrag["report"]["all_streams_contiguous"], true);
        assert!(defrag_out.exists());

        // 16. hwp_canonicalize
        let canon = call_tool(
            &mut srv,
            23,
            "hwp_canonicalize",
            json!({ "path": demo_hwp.to_string_lossy() }),
        );
        assert_eq!(canon["report"]["semantic_equivalent"], true);

        // 17. hwp_pdf_preflight
        let pdf_path = dir.path().join("preflight.pdf");
        let demo_core = DocumentCore::new(Document::sample_demo());
        let tree0 = demo_core.build_page_layer_tree(0).unwrap();
        std::fs::write(
            &pdf_path,
            pdf::render_pdf_bytes_with_options(&[tree0], false),
        )
        .unwrap();
        let preflight = call_tool(
            &mut srv,
            24,
            "hwp_pdf_preflight",
            json!({
                "path": pdf_path.to_string_lossy(),
                "standard": "pdfx4"
            }),
        );
        assert_eq!(preflight["report"]["page_count"], 1);

        // 18. hwp_forms_extract & hwp_forms_fill
        let extracted = call_tool(
            &mut srv,
            25,
            "hwp_forms_extract",
            json!({ "path": demo_hwp.to_string_lossy(), "format": "json" }),
        );
        assert!(extracted["field_count"].as_u64().unwrap() >= 1);

        let forms_out = dir.path().join("forms_filled.hwpx");
        let filled = call_tool(
            &mut srv,
            26,
            "hwp_forms_fill",
            json!({
                "path": demo_hwp.to_string_lossy(),
                "data": { "성명": "홍길동", "부서": "연구개발팀" },
                "output": forms_out.to_string_lossy()
            }),
        );
        assert!(filled["report"]["total_applied"].as_u64().unwrap() >= 1);
        assert!(forms_out.exists());
    }
}
