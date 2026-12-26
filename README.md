<p align="center">
  <img src="assets/hwp2x-logo.svg" width="84" alt="hwp2x logo">
</p>

<h1 align="center">hwp2x</h1>

<p align="center">
  <strong>Pure Rust &amp; WebAssembly document engine for HWP 5.0, HWP 3.x, HWPX, HML, and PDF.</strong>
</p>

<p align="center">
  Lossless parser &amp; serializer · Deterministic renderer · Validator · Query engine · CLI · MCP server · WASM
</p>

<p align="center">
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/regression.yml"><img alt="Regression" src="https://github.com/AquilaXk/hwp2x/actions/workflows/regression.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/security.yml"><img alt="Security" src="https://github.com/AquilaXk/hwp2x/actions/workflows/security.yml/badge.svg?branch=main"></a>
  <a href="Cargo.toml"><img alt="MSRV" src="https://img.shields.io/badge/MSRV-Rust%201.88%2B-orange?style=flat-square&logo=rust"></a>
  <a href="src/lib.rs"><img alt="Zero Unsafe" src="https://img.shields.io/badge/unsafe-0%20in%20core-brightgreen?style=flat-square"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square"></a>
</p>

<p align="center">
  <a href="#quick-start"><b>Quick Start</b></a> ·
  <a href="#supported-formats--outputs"><b>Formats</b></a> ·
  <a href="#api--cli-overview"><b>API &amp; CLI</b></a> ·
  <a href="#benchmarks--visual-parity"><b>Benchmarks</b></a> ·
  <a href="#architecture"><b>Architecture</b></a> ·
  <a href="#bug-reports--fix-workflow"><b>Bug Reports</b></a> ·
  <b>English</b> | <a href="README.ko.md">한국어</a>
</p>

---

`hwp2x` parses, converts, edits, validates, queries, merges, audits, and renders Korean Hangul documents (**HWP 5.0**, **HWP 3.x**, **HWPX / KS X 6101**, **HML**) and **PDF** in a single pure-Rust (Edition 2024) and WebAssembly engine with zero C/C++ dependencies, `#![forbid(unsafe_code)]`, and zero production `unwrap()`/`expect()`/`panic!`.

## Highlights

- **Pure Rust & WebAssembly with strict safety bounds.** Built from public format specifications (HWP 5.0 / 3.00, KS X 6101 / OWPML HWPX, HWPML 2.91, ISO 32000-1/2 PDF, PDF/A-2b/3b, PDF/UA-1, PDF/X-4, OASIS ODF 1.2 encryption, MS-WMF/EMF/EMF+, ECMA-376 OOXML DrawingML, OpenType GSUB/GPOS/USE/MATH, UAX #9/#14/#24/#29/#50/#51, W3C EPUB 3.3, WCAG 2.1). Compiles natively and to `wasm32-unknown-unknown` with a deterministic MS-CFB v3 writer (`CleanCfbWriter`), a recursively-audited **2,370-symbol** public crate surface (down **-52.9%** from `5,030` with `0` unexpanded re-exports), and fail-closed resource bounds across untrusted binary, archive, XML, and PDF inputs.
- **Lossless format, crypto, forensics, and interop support.** Full read/write for HWP 5.0 (`DocInfoSeal` / `UnknownPreservation`, `ViewText` AES-128-ECB, PBKDF2 + AES-128/256-CBC, surgical patchers, CFB slack/polyglot forensics & defrag), HWPX (OASIS ODF 1.2 AES-128/256-CBC, `masterpage*.xml`, `Chart/*.xml`, reproducible ZIP), HML (XXE/DTD/control-char preflight + `<BINDATASTORAGE>`), and legacy HWP 3.x (128B DocInfo, KSSM Johab Hangul & KSC 5601 Hanja, 32 controls). Includes pure-Rust PDF 1.4–1.7 import (`Editable` & `Fidelity` modes) and **DOCX / ODT / RTF / XeLaTeX / EPUB 3.3** export.
- **Korean typesetting, OpenType shaping, and 9 rendering/export backends.** Pure-Rust OpenType GSUB/GPOS/USE/Indic/Arabic/Old Hangul/MATH shaper, variable fonts (`gvar`/`COLR`/`sbix`/WOFF/WOFF2), Knuth-Plass & DP pagination, Active-Set QP table solver, STR R-Tree 2D float placement, micro-typography (`aki`/`yakumono`, optical protrusion, Kinsoku, `tategaki` + `tate-chu-yoko`, Ruby/Dutmal, UAX #9 BiDi), HWP Equation Script v6.0 ↔ LaTeX / MathML / OMML / Typst / AsciiMath / SymPy, 80+ preset shapes, MS-WMF/EMF/EMF+, and 18+ OOXML/OLE chart families. Drives **9 backends** over a 12-plane Paint IR v2: SVG 2.0, tile-parallel PNG / WebP-VP8L, deterministic PDF/A-UA-X4, HTML5 / EPUB 3.3, `H2GPU1` WebGPU/WebGL2 wire stream, Markdown, JSON, PlainText, and office interop.
- **Indexed query engine & federated corpus search.** Zero-copy `RecordCursor`, SWAR UTF-16LE scanning, revision-keyed O(1) `LayoutCache`, **Query Optimizer v4** (Roaring BitSet, RadixTrie/Choseong Hangul index, W-TinyLFU cache, declarative **HQL**, Myers/BK-tree fuzzy search, bounded ReDoS-safe regex, BM25, `EXPLAIN`), and **Sharded BM25F Block-Max WAND** corpus search.
- **Transactional core, formulas, AI/RAG, CLI, MCP, and WASM.** CQRS `DocumentCore` with PieceTable/WAL and Undo/Redo, table formula DAG (120+ functions), sandboxed `HwpScript` VM, layout-aware RAG JSONL chunker, split-run-safe templates, Patience+Myers 3-way AST diff/merge (`.h2mp`), Korean Gov / WCAG 2.1 auto-fix & SARIF diagnostics, **42 CLI subcommands**, **57 MCP JSON-RPC 2.0 tools**, **64 WASM exports**, and the local `hwp2x-studio` playground.

## Supported Formats & Outputs

| Format / Output | Read | Write | Render | Notes / Standards |
| :--- | :---: | :---: | :---: | :--- |
| **HWP 5.0** (`.hwp`) | Yes | Yes | Yes | Lossless `DocInfoSeal`/`UnknownPreservation`; `ViewText` AES-128-ECB + PBKDF2/AES-CBC; CFB forensics & defrag |
| **HWP 3.x** (`.hwp`) | Yes | Yes | Yes | 128B DocInfo, KSSM Johab Hangul & KSC 5601 Hanja, 32 special controls, tables, headers/footers |
| **HWPX** (`.hwpx`, KS X 6101) | Yes | Yes | Yes | Lossless XML preservation, `masterpage*.xml`, `Chart/*.xml`; ODF 1.2 PBKDF2 + AES-128/256-CBC; reproducible ZIP |
| **HML** (`.hml`, HWPML 2.91) | Yes | Yes | Yes | Styles, tables, equations, pictures, textboxes + XXE/DTD/control-char loss-safe preflight (`--allow-lossy`) |
| **PDF 1.4–2.0** (`.pdf`) | Yes | Yes | — | Pure-Rust import (`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`, `/ToUnicode`); deterministic PDF/A-2b/3b, PDF/UA-1 & PDF/X-4 export with font subsetting |
| **WMF / EMF / EMF+ / SVG / Charts** | Yes | — | Yes | 45+ WMF opcodes, EMF/EMF+ vector engine, SVG 1.1/DXF import; 18+ OOXML/OLE & statistical chart families |
| **SVG 2.0 / PNG / WebP-VP8L** | — | Yes | Yes | Deduplicated SVG 2.0 (`--debug-overlay`, `--text-as-paths`), tile-parallel `tiny-skia` PNG / WebP-VP8L, perceptual `diff-visual` (SSIM/MS-SSIM/CIEDE2000) |
| **HTML5 / EPUB 3.3 / H2GPU1** | — | Yes | Yes | Fixed & Semantic HTML5, W3C EPUB 3.3 OCF + MathML, zero-copy `H2GPU1` WebGPU/WebGL2 & Canvas2D wire stream |
| **DOCX / ODT / RTF / XeLaTeX** | — | Yes | — | Interoperability export (`interop-export` / MCP `hwp_export_{docx,odt,rtf,latex}`) with tables, equations & `kotex` |
| **Markdown / `doclang` / OTSL / RAG / JSON / Text** | `doclang` | Yes | — | Structured Markdown, `doclang` DSL, OTSL tables, hierarchical RAG JSONL, Document IR, Paint IR v2, PlainText |

## Quick Start

Requirements: **Rust 1.88+** (Edition 2024). For WebAssembly and `hwp2x-studio` builds, also install the `wasm32-unknown-unknown` target, `wasm-bindgen-cli`, and Node.js 22+.

### CLI Binary

```bash
git clone https://github.com/AquilaXk/hwp2x.git
cd hwp2x
cargo build --release --bin hwp2x

./target/release/hwp2x init-sample -o sample.hwp
./target/release/hwp2x convert sample.hwp -o sample.hwpx
./target/release/hwp2x export-png sample.hwpx -o out_png --dpi 150
./target/release/hwp2x export-pdf sample.hwpx -o sample.pdf --text-as-paths
./target/release/hwp2x hql sample.hwpx "SELECT text FROM paragraphs LIMIT 10"
./target/release/hwp2x rag sample.hwpx --max-tokens 512 -o chunks.jsonl
./target/release/hwp2x interop-export sample.hwpx --format docx -o sample.docx
```

### Rust Library

Use `default-features = false` for library-only builds without the optional `clap` CLI dependency:

```toml
[dependencies]
hwp2x = { git = "https://github.com/AquilaXk/hwp2x", default-features = false }
# Or include the CLI binary feature:
# hwp2x = { git = "https://github.com/AquilaXk/hwp2x" }
```

### WebAssembly & Studio Playground

Build the native CLI, `wasm-bindgen` web bindings (`pkg/`), Node.js WASM E2E suite, and local `hwp2x-studio` playground from source:

```bash
./scripts/build_all.sh
```

Use the generated `pkg/hwp2x.js` bindings in browser or Node.js environments:

```js
import init, {
  HwpDocument,
  query_hql_json,
  extract_rag_jsonl,
  convert_equation_syntax,
} from './pkg/hwp2x.js';

await init();
const doc = HwpDocument.createSample();
doc.beginTransaction('fill');
doc.putFieldText('성명', '홍길동');
doc.commitTransaction();
const pdfBytes = doc.exportPdf(false);

// Stateless WASM pipelines
const hql = JSON.parse(query_hql_json(doc.exportHwpx(), 'text ~ "홍길동" LIMIT 10'));
const ragJsonl = extract_rag_jsonl(doc.exportHwpx(), 512);
const latex = convert_equation_syntax('{a+b} over {c}', 'eqedit', 'latex');
```

### Built-in MCP Server

```bash
./target/release/hwp2x mcp-serve   # 57 JSON-RPC 2.0 tools over stdio
```

## API & CLI Overview

Build, query, and export documents programmatically in Rust:

```rust
use hwp2x::DocumentBuilder;

let core = DocumentBuilder::new()
    .title("Quarterly Report")
    .heading(1, "Summary")
    .paragraph("Rust-native HWP 5.0 / HWPX document engine.")
    .table_from_rows(["Item", "Amount"], [["Total", "1000"]])
    .build_core();

let hits = core.query().in_table().contains("Total").ranked().limit(10).execute();
let hwpx_bytes = core.export_hwpx()?;
assert_eq!(hits.hits.len(), 1);
# Ok::<(), hwp2x::Hwp2xError>(())
```

Key CLI subcommands (**42 total**):

| Command | Purpose |
| :--- | :--- |
| `hwp2x info <file>` / `inspect <file>` / `capabilities` | Metadata, structural + BinData + validation JSON report, or engine capability manifest |
| `hwp2x convert <in> -o <out>` / `import-pdf` | Loss-checked conversion across HWP 5.0/3.x/HWPX/HML and pure-Rust PDF 1.4–1.7 import (`editable`\|`fidelity`) |
| `hwp2x export-svg` / `export-png` / `export-pdf` / `epub` | Deduplicated SVG 2.0, tile-parallel PNG, deterministic PDF/A-UA-X4, and W3C EPUB 3.3 export |
| `hwp2x interop-export <in> --format <fmt>` | Interoperability export to `docx`, `odt`, `rtf`, `latex` (`kotex`), or `epub` |
| `hwp2x hql` / `query` / `explain-query` / `corpus-search` | Declarative HQL, Query Optimizer v4 (Roaring/RadixTrie/W-TinyLFU), `EXPLAIN`, and BM25F corpus search |
| `hwp2x rag` / `template` / `script` / `doclang` | Layout-aware RAG JSONL chunking, split-run-safe template filling, sandboxed `HwpScript` VM, and `doclang`/OTSL |
| `hwp2x render-diff` / `diff-visual` / `diff-ast` / `merge` | Exact pixel diff, perceptual SSIM/MS-SSIM/GMSD/CIEDE2000 heatmap, Patience+Myers AST diff (`.h2mp`), and 3-way merge |
| `hwp2x validate` / `auto-fix` / `forensics` / `defrag` | Structural/GOV/WCAG 2.1 validation, automated repair, binary/polyglot forensics, and CFB slack defragmentation |
| `hwp2x scan-threats` / `redact` / `sanitize` / `fill-fields` | Threat/PII/BiDi/prompt-injection scanning, redaction, sanitization, and field filling |
| `hwp2x bench` / `corpus-test` / `mcp-serve` | Micro-benchmarks, parallel corpus harness, and **57-tool** MCP JSON-RPC 2.0 stdio server |

<details>
<summary>All 42 CLI subcommands, 57 MCP tools &amp; 64 WASM exports</summary>

- **CLI (42):** `capabilities`, `info`, `inspect`, `validate`, `dump`, `dump-pages`, `search`, `query`, `explain-query`, `hql`, `rag`, `template`, `auto-fix`, `forensics`, `epub`, `diff`, `diff-ast`, `render-diff`, `diff-visual`, `defrag`, `merge`, `scan-threats`, `script`, `corpus-search`, `interop-export`, `bench`, `redact`, `sanitize`, `corpus-test`, `doclang`, `export-html`, `export-md`, `to-markdown`, `to-html`, `export-svg`, `export-png`, `export-pdf`, `import-pdf`, `convert`, `fill-fields`, `init-sample`, `mcp-serve`.
- **MCP JSON-RPC 2.0 tools (57):** `hwp_info`, `hwp_search`, `hwp_fill_fields`, `hwp_validate`, `hwp_to_markdown`, `hwp_to_html`, `hwp_export_svg`, `hwp_export_png`, `hwp_export_pdf`, `hwp_import_pdf`, `hwp_open`, `hwp_doc_info`, `hwp_doc_search`, `hwp_doc_edit`, `hwp_doc_fill_fields`, `hwp_doc_recalc`, `hwp_doc_hwpctl`, `hwp_doc_save`, `hwp_doc_close`, `hwp_doclang_compile`, `hwp_doclang_export`, `hwp_export_otsl`, `hwp_export_html`, `hwp_export_markdown`, `hwp_merge_documents`, `hwp_scan_threats`, `hwp_redact_pii`, `hwp_query_advanced`, `hwp_explain_query`, `hwp_validate_accessibility`, `hwp_hit_test`, `hwp_table_formula_eval`, `hwp_extract_charts`, `hwp_inspect_lossless`, `hwp_render_diff`, `hwp_hql_query`, `hwp_rag_chunk`, `hwp_template_fill`, `hwp_auto_fix`, `hwp_forensics_audit`, `hwp_korean_lint`, `hwp_diff_documents`, `hwp_merge_three_way`, `hwp_export_epub3`, `hwp_export_docx`, `hwp_export_odt`, `hwp_export_rtf`, `hwp_export_latex`, `hwp_equation_convert`, `hwp_run_script`, `hwp_corpus_search`, `hwp_visual_diff`, `hwp_cfb_defrag`, `hwp_canonicalize`, `hwp_pdf_preflight`, `hwp_forms_extract`, `hwp_forms_fill`.
- **WASM `HwpDocument` methods (54):** lifecycle (`new`, `create_blank`, `create_sample`, `compile_doclang`, `import_pdf`), state & transactions (`revision`, `page_count`, `dirty_pages`, `begin_transaction`, `commit_transaction`, `rollback_transaction`, `undo_stack_summary`, `can_undo`, `can_redo`, `undo`, `redo`), editing & `hwpctl` (`field_list_json`, `get_field_text`, `put_field_text`, `execute_command_json`, `run_hwpctl_action`), interactive geometry (`hit_test_point`, `caret_geometry`, `selection_rects`), query/validation/forensics/AI (`info_json`, `search_json`, `query_advanced`, `explain_query`, `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_json`, `auto_fix_hwpx`, `fill_template_json`, `fill_template_hwpx`, `diff_with_bytes_json`, `scan_threats`, `validate_json`, `validate_with_profile`), rendering & export (`render_page_svg`, `get_page_layer_tree`, `render_page_gpu_wire`, `export_hwp`, `export_hwpx`, `export_pdf`, `export_epub3`, `export_doclang`, `export_otsl`, `export_html_fixed`, `export_html_semantic`, `export_markdown`, `to_markdown`, `to_html`).
- **Stateless WASM pipelines (10):** `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_hwpx`, `export_epub3_bytes`, `convert_equation_syntax`, `render_page_gpu_wire`, `fill_template_hwpx`, `diff_documents_json`.

</details>

## Benchmarks & Visual Parity

All metrics below are reproduced directly from the repository-tracked corpus under `fixtures/samples/` (**74** `Apache-2.0` fixtures, `1,417,516 B` / `1.35 MiB` total: **54** pinned external permissive real-world fixtures from `neolord0/hwplib` [25 HWP 5.0] and `neolord0/hwpxlib` [29 HWPX] + **14** synthetic valid + **6** malformed adversarial inputs, SHA-256 pinned in `fixtures/samples/MANIFEST.sha256.tsv`). Full dual-platform tables and known gaps are in [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md), [docs/QUALITY_QUEUE.md](docs/QUALITY_QUEUE.md), and [docs/CORPUS_FEATURE_MATRIX.md](docs/CORPUS_FEATURE_MATRIX.md).

> **Oracle scope:** Automated verification uses open independent reference engines (**Poppler `pdftoppm`/`pdftotext`** and a **headless office suite `soffice`**) accounting for **91.4%** of all visual checks (`106 / 116`). Proprietary desktop viewers are outside the automated CI oracle.

| Verification Suite | Linux CI Enforced (`ubuntu-latest`) | macOS Local (`aarch64`) |
| :--- | :--- | :--- |
| **Hygiene, Safety & Corpus Manifest** | `#![forbid(unsafe_code)]`, **0** prod `unwrap()`/`expect()`/`panic!`, **74 / 74** manifest hashes (**54** external + **20** synthetic); **0** Clippy warnings (stable, MSRV 1.88.0, `wasm32`) | Identical **74 / 74** manifest & static safety audit |
| **Recursive Public API & Non-Bypass SemVer** | **2,370** fully expanded symbols (`reexport=0`) + non-bypass `scripts/check_semver.sh` (blocks same-commit/same-version advances, requires `### Breaking Changes`) | Identical `v0.4.0` SemVer guard |
| **Independent Poppler `pdftoppm` Cross-Check** | **60 docs / 76 pages PASS** (Ubuntu CI calibrated: SSIM **`0.9593–1.0000`**, external tables **SSIM `0.9963–1.0000` / FG `0.950–0.996`**) | **60 docs / 76 pages PASS** — SSIM **`0.9692–1.0000`**, external tables **SSIM `0.9960–1.0000` / FG `0.950–0.996`** |
| **Independent Headless `soffice` + `pdftotext`** | **30 / 30 cases** Ubuntu CI calibrated (SSIM **`0.6218–0.9953`**, `22 / 30` exact pages, **4 / 4 post-edit `edit_ok=True`**; `soffice` math module enabled for DOCX `<m:oMath>`) | **30 / 30 PASS** — SSIM **`0.6966–0.9953`**, `pdftotext` recall **`0.963–1.000`** (29/29 ODT/DOCX), **4 / 4 post-edit `edit_ok=True`** |
| **Tracked HWP5 ↔ HWPX Pairs (Self-Check)** | **8 / 8 pages PASS** — exact **`0.000%`** mismatch, **SSIM `1.00000`**, **FG `1.0000`**, **Ink IoU `1.0000`** | **8 / 8 pages PASS** — exact **`0.000%`** mismatch |
| **Coverage, Fuzzing, Matrix & Monotonic Ratchets** | Unconditional CI line coverage floor (`>= 55%`), **5** seeded `libFuzzer` targets (`fuzz/`), **15 / 15** tightened feature-matrix gates, monotonic visual ratchet (`docs/visual-baseline.json`), `<= 2.0x` bench ratchet (`docs/bench-baseline.json`) | Identical monotonic guard & quality queue (`docs/QUALITY_QUEUE.md`) |

Steady-state release median benchmarks (`python3 scripts/check_bench_regression.py --check`, warm-up + median of 5 runs × 10 iterations, enforced `<= 2.0x` in CI):

| Fixture | Linux CI (`x86_64`) Parse / Layout / PNG p0 | macOS (`aarch64`) Parse / Layout / PNG p0 |
| :--- | ---: | ---: |
| `valid/multipage_report.hwp` (5p) | `1.191 ms` / `1.028 ms` / `10.308 ms` | **`0.834 ms`** / **`0.880 ms`** / **`9.345 ms`** |
| `valid/sample_demo.hwpx` (1p) | `0.570 ms` / `0.164 ms` / `4.125 ms` | **`0.513 ms`** / **`0.060 ms`** / **`2.586 ms`** |
| `external/hwplib_table.hwp` (1p) | `0.357 ms` / `0.090 ms` / `3.800 ms` | **`0.303 ms`** / **`0.033 ms`** / **`1.251 ms`** |
| `external/hwpxlib_simple_table.hwpx` (1p) | `0.773 ms` / `0.070 ms` / `3.110 ms` | **`0.656 ms`** / **`0.017 ms`** / **`0.982 ms`** |

## Architecture

```mermaid
flowchart LR
  IN["HWP 5.0 / 3.x / HWPX / HML / PDF"] --> PARSE["Parsers & Fail-Closed Limits"]
  PARSE --> IR["Lossless Document IR"]
  IR --> CORE["DocumentCore (CQRS / Query v4 / Formulas / RAG)"]
  IR --> SER["Deterministic Serializers & Interop"]
  CORE --> LAYOUT["OpenType Shaping & Pagination"]
  LAYOUT --> PAINT["12-Plane Paint IR v2"]
  PAINT --> OUT["SVG / PNG / WebP / PDF-A-UA-X4 / HTML5 / EPUB / H2GPU1"]
```

<details>
<summary>Module layout &amp; configuration reference</summary>

| Module | Responsibilities |
| :--- | :--- |
| `src/parser/` | Lossless HWP 5.0 (+ CFB forensics & crypto), HWP 3.x (Johab/Hanja), HWPX (+ ODF crypto), HML 2.x |
| `src/serializer/` | WASM-safe MS-CFB v3 writer (`CleanCfbWriter`), CFB defrag, reproducible ZIP, HWP 5.0 / HWPX / HML / HWP 3.x writers |
| `src/model/` | Unified `Document` / `DocumentLossless` IR, `DocInfoSeal`, `UnknownPreservation`, AST diff/patch (`.h2mp`) |
| `src/pdf_import/` | Pure-Rust PDF 1.4–1.7 parser (`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`) & reconstructor |
| `src/interop/` | Pure-Rust DOCX, ODT, RTF, XeLaTeX (`kotex`), and EPUB 3.3 exporters |
| `src/document_core/` | CQRS transactions, PieceTable/WAL, WYSIWYG editor core, Query Optimizer v4 (HQL/BM25F), 120+ formulas, `HwpScript` VM, RAG chunker, `hwpctl`, threat/PII redact & sanitize |
| `src/renderer/`, `src/paint/` | OpenType GSUB/GPOS/USE/MATH shaping, Knuth-Plass/DP pagination, Active-Set QP tables, STR R-Tree floats, Equation v6.0, 12-plane Paint IR v2 & 9 backends |
| `src/emf/`, `src/ooxml_chart/` | MS-WMF/EMF/EMF+ GDI vector engine and 18+ OOXML/OLE & statistical chart families |
| `src/validator/`, `src/dx/` | Structural / `public-official` / WCAG 2.1 validation, auto-fix, SARIF diagnostics, ergonomic DX facade & templates |
| `src/main.rs`, `src/mcp/`, `src/wasm_api.rs` | 42-subcommand CLI (`--features cli`), 57-tool stdio MCP server, and 64-export `wasm-bindgen` API (`--features wasm`) |

- **Deterministic CLI exit codes:** `0` success, `1` I/O or runtime error, `2` validation failure or visual diff threshold exceeded, `3` unsupported feature or missing password, `4` invalid or corrupted input.
- **Cargo features (`rust-version = "1.88"`):** `default = ["cli"]`, `cli = ["dep:clap"]`, `wasm = ["dep:wasm-bindgen"]`. Library-only consumers can opt out of `clap` with `default-features = false`.

</details>

## Bug Reports & Fix Workflow

This repository uses **GitHub Issues strictly for reproducible bug reports** and tracks fixes openly from report to regression test to `main`. Both English and Korean reports are welcome.

| Need | Where to Go |
| :--- | :--- |
| Crash, parse/write error, CLI/WASM/MCP/API defect | [Open a Bug Report](https://github.com/AquilaXk/hwp2x/issues/new?template=bug_report.yml) |
| Layout shift, glyph/table/equation/chart mismatch | [Open a Rendering / Visual Bug](https://github.com/AquilaXk/hwp2x/issues/new?template=visual_regression.yml) |
| Security vulnerability (untrusted input DoS, path traversal, crypto, sanitizer) | [Report Privately via Security Advisories](https://github.com/AquilaXk/hwp2x/security/advisories/new) |
| Usage questions, integration help, or ideas | [GitHub Discussions](https://github.com/AquilaXk/hwp2x/discussions) |
| Browse verified bug fixes | [Closed Bug Issues](https://github.com/AquilaXk/hwp2x/issues?q=is%3Aissue+is%3Aclosed+label%3Abug) |

**How reported bugs are resolved:**
1. **Reproduce & Triage:** Confirmed reports receive `confirmed` and subsystem labels (`area: hwp5`, `area: renderer`, `visual-parity`, etc.).
2. **Regression Test First:** A minimal failing test capturing the exact defect is added before changing implementation code.
3. **Fix & Verify:** Fixes must pass hygiene checks, formatting, Clippy (`native` + `wasm32`), full test suites, Public API / SemVer guards, tracked-corpus visual parity (`<= 2.0%`), byte-deterministic PDF checks, and Trivy/Semgrep security scans.
4. **Ship & Document:** The fix lands on `main`, and the issue is closed with the commit reference and verification summary.

## Documentation

- [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md) — Dual-platform (Linux CI & macOS) visual parity, independent external oracle results & release benchmarks
- [docs/QUALITY_QUEUE.md](docs/QUALITY_QUEUE.md) — Tracked worst-case visual quality queue and resolved Round 3 defects
- [docs/CORPUS_FEATURE_MATRIX.md](docs/CORPUS_FEATURE_MATRIX.md) — Tracked Feature × Sample coverage matrix (74 fixtures, 54 external, 15 dimensions)
- [PROVENANCE.md](PROVENANCE.md) — Specification boundary & tracked sample corpus provenance
- [CHANGELOG.md](CHANGELOG.md) — Release history and milestone summaries
- [CONTRIBUTING.md](CONTRIBUTING.md) — Contribution policy and local CI verification checklist
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — Contributor Covenant 2.1 community standards
- [SECURITY.md](SECURITY.md) — Security model and private vulnerability disclosure
- [THIRD_PARTY.md](THIRD_PARTY.md) — Third-party dependency notices and licenses

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [THIRD_PARTY.md](THIRD_PARTY.md) for third-party dependency licenses.
