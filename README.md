<p align="center">
  <img src="assets/hwp2x-logo.svg" width="80" alt="hwp2x">
</p>

<h1 align="center">hwp2x</h1>

<p align="center">
  Clean-room, high-performance HWP 5.0 / HWP 3.x / HWPX / HML / PDF document engine in pure Rust &amp; WebAssembly.
</p>

<p align="center">
  <a href="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/AquilaXk/hwp2x/actions/workflows/ci.yml/badge.svg?branch=main&style=flat-square"></a>
  <a href="https://github.com/AquilaXk/hwp2x/releases"><img alt="Release" src="https://img.shields.io/github/v/release/AquilaXk/hwp2x?include_prereleases&style=flat-square"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square"></a>
</p>

<p align="center">
  <a href="#quick-start"><b>Quick start</b></a> ·
  <a href="#api--cli-overview"><b>API &amp; CLI</b></a> ·
  <a href="#benchmarks--visual-parity"><b>Benchmarks</b></a> ·
  <a href="#architecture"><b>Architecture</b></a> ·
  <a href="#documentation"><b>Docs</b></a> ·
  <a href="#bug-reports"><b>Bug reports</b></a> ·
  <b>English</b> | <a href="README.ko.md">한국어</a>
</p>

`hwp2x` parses, converts, edits, validates, queries, merges, audits, and renders Korean Hangul documents (**HWP 5.0**, **HWP 3.x**, **HWPX / KS X 6101**, **HML**) and **PDF** in a single zero-C-dependency, zero-`unsafe` core pure-Rust (Edition 2024) & WebAssembly engine — **607,441 pure core production LOC** (**921,172 total `.rs` LOC** across **750 files**, `wasm32`-safe, **2,009/2,009 automated tests passing**, **0 clippy warnings** on native + `wasm32`).

## Highlights

- **100% clean-room pure Rust & WebAssembly (zero `unsafe` in core).** Independently engineered from public file-format specifications (Hancom HWP 5.0 / 3.00, KS X 6101 / OWPML HWPX, HWPML 2.91, ISO 32000-1/2 PDF, PDF/A-2b/3b, PDF/UA-1, PDF/X-4, OASIS ODF 1.2 encryption, MS-WMF/EMF/EMF+, ECMA-376 OOXML DrawingML, OpenType GSUB/GPOS/USE/MATH, UAX #9/#14/#24/#29/#50/#51, W3C EPUB 3.3, WCAG 2.1). Compiles natively and to `wasm32-unknown-unknown` with a deterministic WASM-safe MS-CFB v3 writer (`CleanCfbWriter`) and forensic CFB defragmenter.
- **Full lossless format, crypto, forensics & interop coverage.** Lossless read/write for HWP 5.0 (`DocInfoSeal` / `UnknownPreservation`, `ViewText` AES-128-ECB, PBKDF2 + AES-128/256-CBC, surgical patchers, CFB slack/polyglot forensics & defrag), HWPX (OASIS ODF 1.2 AES-128/256-CBC, `masterpage*.xml`, `Chart/*.xml`, reproducible ZIP), HML (XXE/DTD/control-char preflight + `<BINDATASTORAGE>`), and legacy HWP 3.x (128B DocInfo, KSSM Johab Hangul & KSC 5601 Hanja, 32 controls). Pure-Rust PDF 1.4–1.7 import (`Flate`+PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `/XRef`/`/ObjStm`, `Editable` & `Fidelity` modes) plus **DOCX / ODT / RTF / XeLaTeX / EPUB 3.3** interoperability export.
- **Deep Hancom typesetting, OpenType shaping, 9 rendering/export backends & 12-plane Paint IR v2.** Pure-Rust OpenType GSUB/GPOS/USE/Indic/Arabic/Old Hangul/MATH shaper, variable fonts (`gvar`/`COLR`/`sbix`/WOFF/WOFF2), Knuth-Plass & DP pagination, Active-Set QP table solver, STR R-Tree 2D float placement, Hancom micro-typography (`aki`/`yakumono`, optical protrusion, Kinsoku, `tategaki` + `tate-chu-yoko`, Ruby/Dutmal, UAX #9 BiDi), Hancom Equation Script v6.0 ↔ LaTeX / MathML / OMML / Typst / AsciiMath / SymPy, 80+ preset shapes, WordArt-24/3D, SmartArt/Sugiyama DAG/BPMN, MS-WMF/EMF/EMF+, and **18+ OOXML/OLE & 3D/statistical chart families**. Drives **9 rendering/export backends**: SVG 2.0 dedup, tile-parallel PNG / WebP-VP8L (`tiny-skia` + 256-level AA + 16-bit HDR compositor), deterministic PDF/A-UA-X4 (TrueType/CFF CIDFontType2 subsetting, `/Outlines`, `/OCG`, `/Annots`, imposition/tiling, preflight), HTML5 / EPUB 3.3, **`H2GPU1` WebGPU/WebGL2 wire stream**, Markdown, JSON, PlainText, and DOCX/ODT/RTF/XeLaTeX interop.
- **Query Optimizer v4 & federated corpus search.** Zero-copy `RecordCursor`, SWAR UTF-16LE scanning, revision-keyed O(1) `LayoutCache` (**49,900×** speedup), **Query Optimizer v4** (Roaring BitSet, RadixTrie/Choseong Hangul index, W-TinyLFU cache, declarative **HQL**, Myers/BK-tree fuzzy search, ReDoS-safe bounded regex, phrase/proximity BM25, `EXPLAIN`), and **Sharded BM25F Block-Max WAND** multi-document corpus search.
- **WYSIWYG Editor Pro, CQRS core, 120+ formulas, AI/RAG, 42 CLI / 57 MCP / 105 `hwpctl` & npm SDKs.** Transactional CQRS core with PieceTable/WAL, **WYSIWYG Editor Pro** (Korean IME composition, Hancom keymaps, Korean orthography/spacing linter, YATA/RGA CRDT + OT collaboration), Kahn-DAG table formula engine (**120+ functions**, pivot/conditional formatting), sandboxed `HwpScript` VM, layout-aware **AI/RAG JSONL chunker**, split-run-safe templates, Patience+Myers 3-way AST diff/merge (`.h2mp`), Korean Gov/WCAG 2.1 auto-fix & SARIF diagnostics, **105 `hwpctl` ops**, **42 CLI subcommands**, **57 MCP JSON-RPC 2.0 tools**, **54 WASM `HwpDocument` methods + 10 stateless WASM pipelines**, `@hwp2x/core@0.3.0`, `@hwp2x/editor@0.3.0`, and `hwp2x-studio`.

## Supported Formats & Outputs

| Format / Output | Read | Write | Render | Notes / Standards |
| :--- | :---: | :---: | :---: | :--- |
| **HWP 5.0** (`.hwp`) | Yes | Yes | Yes | Lossless `DocInfoSeal`/`UnknownPreservation`; `ViewText` AES-128-ECB + PBKDF2/AES-CBC; CFB forensics & defrag |
| **HWP 3.x** (`.hwp`) | Yes | Yes | Yes | 128B DocInfo, KSSM Johab Hangul & KSC 5601 Hanja, 32 special controls, tables, headers/footers |
| **HWPX** (`.hwpx`, KS X 6101) | Yes | Yes | Yes | Lossless XML preservation, `masterpage*.xml`, `Chart/*.xml`; ODF 1.2 PBKDF2 + AES-128/256-CBC; reproducible ZIP |
| **HML** (`.hml`, HWPML 2.91) | Yes | Yes | Yes | Full styles/tables/equations/pictures/textboxes + XXE/DTD/control-char loss-safe preflight (`--allow-lossy`) |
| **PDF 1.4–2.0** (`.pdf`) | Yes | Yes | — | Pure-Rust import (`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`, `/ToUnicode`, `Editable`/`Fidelity`); deterministic PDF/A-2b/3b, PDF/UA-1 & PDF/X-4 export with CIDFontType2/CFF subsetting & preflight |
| **WMF / EMF / EMF+ / SVG / Charts** | Yes | — | Yes | 45+ WMF opcodes, EMF/EMF+ transforms/paths/clip/gradients/alpha, SVG 1.1/DXF import; 18+ OOXML/OLE & 3D/stat chart families |
| **SVG 2.0 / PNG / WebP-VP8L** | — | Yes | Yes | Deduplicated SVG 2.0 (`--debug-overlay`, `--text-as-paths`), tile-parallel `tiny-skia` PNG / WebP-VP8L, perceptual `diff-visual` (SSIM/MS-SSIM/CIEDE2000) |
| **HTML5 / EPUB 3.3 / H2GPU1** | — | Yes | Yes | Fixed & Semantic HTML5, W3C EPUB 3.3 OCF + MathML, zero-copy `H2GPU1` WebGPU/WebGL2 & Canvas2D wire stream |
| **DOCX / ODT / RTF / XeLaTeX** | — | Yes | — | Clean-room interoperability export (`interop-export` / MCP `hwp_export_{docx,odt,rtf,latex}`) with tables, equations & `kotex` |
| **Markdown / `doclang` / OTSL / RAG / JSON / Text** | `doclang` | Yes | — | Structured Markdown, `doclang` DSL, OTSL tables, hierarchical RAG JSONL, Document IR, Paint IR v2, PlainText |

## Quick start

Requirements: Rust stable (Edition 2024). For WASM and TypeScript SDK builds, also install the `wasm32-unknown-unknown` target, `wasm-bindgen-cli`, and Node.js 22+.

### CLI binary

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

### Rust crate

```toml
[dependencies]
hwp2x = { git = "https://github.com/AquilaXk/hwp2x" }
```

### WebAssembly & npm SDKs (`@hwp2x/core`, `@hwp2x/editor`)

Install from npm:

```bash
npm install @hwp2x/core
# or with the 3-line embeddable web editor:
npm install @hwp2x/editor @hwp2x/core
```

Or build the full native CLI, WASM bundle, Node E2E suite, Studio playground, and both npm packages from source:

```bash
./scripts/build_all.sh   # native CLI (22.14 MiB), pkg/hwp2x_bg.wasm (3.01 MB gz), 20/20 Node E2E, Studio, @hwp2x/core, @hwp2x/editor
```

```ts
import {
  init,
  HwpDocument,
  queryHql,
  extractRagChunks,
  koreanLint,
  forensicsAudit,
  exportEpub3,
  convertEquationSyntax,
} from '@hwp2x/core';

await init();
const doc = HwpDocument.createSample();
doc.beginTransaction('fill');
doc.putFieldText('성명', '홍길동');
doc.commitTransaction();
const pdfBytes = doc.exportPdf(true);

// Stateless WASM pipelines
const hql = queryHql(doc.exportHwpx(), 'SELECT text FROM paragraphs LIMIT 10');
const chunks = extractRagChunks(doc.exportHwpx(), 512);
const latex = convertEquationSyntax('a over b', 'eqedit', 'latex'); // \frac{a}{b}
```

```ts
import { createEditor } from '@hwp2x/editor';

const editor = await createEditor('#editor', { studioUrl: './hwp2x-studio/index.html' });
editor.putFieldText('성명', '홍길동');
const ragJsonl = await editor.requestRagJsonl(512);
```

### Built-in MCP server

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
    .paragraph("Clean-room HWP 5.0 / HWPX document engine.")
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
| `hwp2x info <file>` / `inspect <file>` / `capabilities` | Metadata, structural + BinData + validation JSON report, or full engine capability manifest |
| `hwp2x convert <in> -o <out>` / `import-pdf` | Loss-checked conversion across HWP 5.0/3.x/HWPX/HML and pure-Rust PDF 1.4–1.7 import (`editable`\|`fidelity`) |
| `hwp2x export-svg` / `export-png` / `export-pdf` / `epub` | Deduplicated SVG 2.0, tile-parallel PNG, deterministic PDF/A-UA-X4, and W3C EPUB 3.3 export |
| `hwp2x interop-export <in> --format <fmt>` | Clean-room export to `docx`, `odt`, `rtf`, `latex` (`kotex`), or `epub` |
| `hwp2x hql` / `query` / `explain-query` / `corpus-search` | Declarative HQL, Query Optimizer v4 (Roaring/RadixTrie/W-TinyLFU), `EXPLAIN`, and Sharded BM25F Block-Max WAND corpus search |
| `hwp2x rag` / `template` / `script` / `doclang` | Layout-aware RAG JSONL chunking, split-run-safe template filling, sandboxed `HwpScript` VM, and `doclang`/OTSL |
| `hwp2x render-diff` / `diff-visual` / `diff-ast` / `merge` | Exact pixel diff, perceptual SSIM/MS-SSIM/GMSD/CIEDE2000 heatmap, Patience+Myers AST diff (`.h2mp`), and 3-way merge |
| `hwp2x validate` / `auto-fix` / `forensics` / `defrag` | Structural/GOV/WCAG 2.1 validation, automated repair, binary/polyglot forensics, and CFB slack defragmentation |
| `hwp2x scan-threats` / `redact` / `sanitize` / `fill-fields` | Threat/PII/BiDi/prompt-injection scanning, redaction, hygiene sanitization, and field filling |
| `hwp2x bench` / `corpus-test` / `mcp-serve` | Micro-benchmarks, parallel corpus harness, and **57-tool** MCP JSON-RPC 2.0 stdio server |

<details>
<summary>All 42 CLI subcommands, 57 MCP tools &amp; 64 WASM exports (54 HwpDocument methods + 10 stateless pipelines)</summary>

- **CLI (42):** `capabilities`, `info`, `inspect`, `validate`, `dump`, `dump-pages`, `search`, `query`, `explain-query`, `hql`, `rag`, `template`, `auto-fix`, `forensics`, `epub`, `diff`, `diff-ast`, `render-diff`, `diff-visual`, `defrag`, `merge`, `scan-threats`, `script`, `corpus-search`, `interop-export`, `bench`, `redact`, `sanitize`, `corpus-test`, `doclang`, `export-html`, `export-md`, `to-markdown`, `to-html`, `export-svg`, `export-png`, `export-pdf`, `import-pdf`, `convert`, `fill-fields`, `init-sample`, `mcp-serve`.
- **MCP JSON-RPC 2.0 tools (57):** `hwp_info`, `hwp_search`, `hwp_fill_fields`, `hwp_validate`, `hwp_to_markdown`, `hwp_to_html`, `hwp_export_svg`, `hwp_export_png`, `hwp_export_pdf`, `hwp_import_pdf`, `hwp_open`, `hwp_doc_info`, `hwp_doc_search`, `hwp_doc_edit`, `hwp_doc_fill_fields`, `hwp_doc_recalc`, `hwp_doc_hwpctl`, `hwp_doc_save`, `hwp_doc_close`, `hwp_doclang_compile`, `hwp_doclang_export`, `hwp_export_otsl`, `hwp_export_html`, `hwp_export_markdown`, `hwp_merge_documents`, `hwp_scan_threats`, `hwp_redact_pii`, `hwp_query_advanced`, `hwp_explain_query`, `hwp_validate_accessibility`, `hwp_hit_test`, `hwp_table_formula_eval`, `hwp_extract_charts`, `hwp_inspect_lossless`, `hwp_render_diff`, `hwp_hql_query`, `hwp_rag_chunk`, `hwp_template_fill`, `hwp_auto_fix`, `hwp_forensics_audit`, `hwp_korean_lint`, `hwp_diff_documents`, `hwp_merge_three_way`, `hwp_export_epub3`, `hwp_export_docx`, `hwp_export_odt`, `hwp_export_rtf`, `hwp_export_latex`, `hwp_equation_convert`, `hwp_run_script`, `hwp_corpus_search`, `hwp_visual_diff`, `hwp_cfb_defrag`, `hwp_canonicalize`, `hwp_pdf_preflight`, `hwp_forms_extract`, `hwp_forms_fill`.
- **WASM `HwpDocument` methods (54):** lifecycle (`new`, `create_blank`, `create_sample`, `compile_doclang`, `import_pdf`), state & transactions (`revision`, `page_count`, `dirty_pages`, `begin_transaction`, `commit_transaction`, `rollback_transaction`, `undo_stack_summary`, `can_undo`, `can_redo`, `undo`, `redo`), editing & `hwpctl` (`field_list_json`, `get_field_text`, `put_field_text`, `execute_command_json`, `run_hwpctl_action`), interactive geometry (`hit_test_point`, `caret_geometry`, `selection_rects`), query/validation/forensics/AI (`info_json`, `search_json`, `query_advanced`, `explain_query`, `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_json`, `auto_fix_hwpx`, `fill_template_json`, `fill_template_hwpx`, `diff_with_bytes_json`, `scan_threats`, `validate_json`, `validate_with_profile`), rendering & export (`render_page_svg`, `get_page_layer_tree`, `render_page_gpu_wire`, `export_hwp`, `export_hwpx`, `export_pdf`, `export_epub3`, `export_doclang`, `export_otsl`, `export_html_fixed`, `export_html_semantic`, `export_markdown`, `to_markdown`, `to_html`).
- **Stateless WASM pipelines (10):** `query_hql_json`, `extract_rag_jsonl`, `korean_lint_json`, `forensics_audit_json`, `auto_fix_hwpx`, `export_epub3_bytes`, `convert_equation_syntax`, `render_page_gpu_wire`, `fill_template_hwpx`, `diff_documents_json`.

</details>

## Benchmarks & Visual Parity

Verified at Wave 22 (`215fe1c`, `--release`, 96 DPI visual oracle with `<= 2.0%` pixel mismatch gate; full tables in [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md)):

| Verification Suite | Verified Result |
| :--- | :--- |
| **Automated Rust Test Suite (`cargo test --all-targets` + `--doc`)** | **2,009 / 2,009 PASS** (1,775 lib + 231 integration across 10 suites + 3 doc; **0 clippy warnings** native + `wasm32`) |
| **WASM & npm Package E2E (`./scripts/build_all.sh`)** | **20 / 20 Node WASM E2E PASS**; `@hwp2x/core@0.3.0` (`3.0 MB` packed, 19 files) & `@hwp2x/editor@0.3.0` (`6.9 kB` packed, 5 files) Node 22 ESM PASS |
| **Real-World Corpus (`corpus-test --render-svg`)** | **209 / 209** unencrypted files parsed, paginated & SVG-rendered in **2.51 s** (2 encrypted skipped, **0 failures/panics**) |
| **Hancom Viewer PDF Oracle (20 pages @ 96 DPI)** | **20 / 20 PASS** (`0.142% – 0.845%`, avg **`0.271%`**, avg SSIM **`0.9890`**, exact page counts) |
| **Real Hancom HWP5 ↔ HWPX Pairs (40 pairs)** | **40 / 40 PASS** (avg **`0.052%`** mismatch, avg SSIM **`0.9988`**) |
| **Self HWP5 ↔ HWPX & HWP5 → PDF → HWPX Round-Trip** | Self HWP5↔HWPX **`0.000%`** (SSIM **`1.0000`**); HWP5→PDF→HWPX **`1.817%`** (SSIM **`0.9374`**) |

Steady-state micro-benchmarks (`hwp2x bench --iterations 100 biz_plan.hwp` — 33,792 B real 6-page HWP 5.0):

| Stage | Release Timing | Notes |
| :--- | ---: | :--- |
| HWP 5.0 Parse | **`6.15 ms`** | Full lossless DocInfo/SecPr/raw-record capture |
| Cold Pagination & Layout | **`3.50 ms`** | Full OpenType shaping, 2D float/table layout & Paint IR v2 |
| Cached Layout (`LayoutCache` O(1) hit) | **`0.00007 ms`** | **49,900×** speedup vs cold layout |
| Query (Linear Scan → Indexed + Cache) | `296.16 µs` → **`1.75 µs`** | **168.8×** speedup (`Query Optimizer v4`) |
| SVG Export (Page 0) | **`0.005 ms`** | Deduplicated Paint IR v2 SVG (1,949 B) |
| Pure-Rust PNG Export (96 DPI) | **`13.87 ms`** | Anti-aliased `tiny-skia` rasterization (56,038 B) |
| Deterministic PDF Export (6 pages) | **`5.71 ms`** | Byte-identical SHA-256 verified (988,154 B) |

## Configuration

<details>
<summary>CLI exit codes, render profiles, PDF import modes, Cargo features &amp; release artifacts</summary>

- **Deterministic CLI exit codes:**
  - `0`: success
  - `1`: I/O or runtime error
  - `2`: validation failure (`validate`) or visual diff threshold exceeded (`render-diff` / `diff-visual`)
  - `3`: unsupported feature or encrypted document without password
  - `4`: invalid or corrupted document format
- **Render profiles (`RenderProfile`):** `Print` (suppresses interactive `ClickHere` placeholder guides for print/PDF/PNG fidelity) and `Screen` (preserves interactive field guides).
- **PDF import profiles (`import-pdf --profile`):**
  - `editable`: reconstructs flowing paragraphs, headings, multi-column text, and ruled table grids for editing.
  - `fidelity`: preserves tighter coordinate geometry and visual placement.
  - Bounded by `PdfResourceProfile` (page, object, decompression, and memory caps).
- **Cargo feature flags:**
  - `default = []`: pure-Rust native library + CLI binary (`hwp2x`).
  - `wasm`: enables `wasm-bindgen` (`HwpDocument` + stateless JS/WASM pipelines for `wasm32-unknown-unknown`).
- **Verified release packaging (`v0.3.0`):**
  - Native CLI (`target/release/hwp2x`): **22.14 MiB**
  - WebAssembly (`pkg/hwp2x_bg.wasm`): **3.01 MB** gzip (`9.96 MiB` raw)
  - npm `@hwp2x/core@0.3.0`: **3.0 MB** packed (`19` files)
  - npm `@hwp2x/editor@0.3.0`: **6.9 kB** packed (`5` files)

</details>

## Architecture

`hwp2x` separates binary/XML format codecs, a lossless unified Document IR, a transactional CQRS & WYSIWYG core (`DocumentCore`), pure-Rust OpenType shaping & Hancom pagination, and a 12-plane **Paint IR v2** (`PaintDocument` / `LayerNode` / `PaintCommand` + `PageLayerTree` v1 compatibility) powering all 9 rendering and export backends. Across Campaigns 1–2 (Waves 1–22), the clean-room codebase reached **607,441 pure core production LOC** (**921,172 total `.rs` LOC** across **750 `.rs` files**) with zero `unsafe` in core and full `wasm32` safety.

<details>
<summary>Module-by-module architecture &amp; repository layout (750 Rust files, 607,441 pure core prod LOC)</summary>

| Module | Pure Prod LOC | Total `.rs` LOC | Files | Responsibilities |
| :--- | ---: | ---: | ---: | :--- |
| `src/renderer/` | **297,646** | 475,834 | 399 | OpenType GSUB/GPOS/USE/MATH shaping, Knuth-Plass/DP layout, Active-Set QP tables, STR R-Tree floats, Equation v6.0, shapes/WordArt/SmartArt, SVG 2.0/PNG/WebP/PDF-A-UA-X4/HTML5/EPUB 3.3, imposition & prepress |
| `src/document_core/` | **99,726** | 134,568 | 112 | CQRS transactions, PieceTable/WAL, WYSIWYG Editor Pro (Korean IME/linter/CRDT/OT), Query Optimizer v4 (Roaring/RadixTrie/W-TinyLFU/HQL/BM25F WAND), 120+ formulas, `HwpScript` VM, RAG chunker, 105 `hwpctl`, Patience+Myers diff/merge |
| `src/parser/` | **48,231** | 63,595 | 50 | Lossless HWP 5.0 (+ CFB forensics/recovery & crypto), HWP 3.x (32 controls & Johab/Hanja), HWPX (+ ODF crypto), HML 2.x |
| `src/paint/` | **30,348** | 44,333 | 30 | 12-plane Paint IR v2 (`PaintDocument`/`LayerNode`/`PaintCommand`), `H2GPU1` WebGPU/WebGL2 wire, Retained Merkle Scene/SAH BVH, 256×256 TileGrid, Skyline GlyphAtlas, `PageLayerTree` v1 compat |
| `src/serializer/` | **29,195** | 41,073 | 45 | WASM-safe MS-CFB v3 writer (`CleanCfbWriter`), CFB defrag, surgical HWP5/HWPX patchers, reproducible ZIP/LZ4, lossless HWP 5.0 / HWPX / HML / HWP 3.x writers |
| `src/model/` | **23,691** | 34,644 | 21 | Lossless Document IR (`LosslessDocument`, `DocInfoSeal`, `UnknownPreservation`, 18 borders, rich tables/shapes/sections/forms) |
| `src/ooxml_chart/` | **21,194** | 28,853 | 22 | 18+ OOXML/OLE, 3D & statistical chart families, Wilkinson ticks, regression/trendlines, theme/HSL transforms, XML patcher |
| `src/emf/` | **20,126** | 25,807 | 23 | MS-WMF (45+ opcodes), MS-EMF, EMF+ GDI vector engine, SVG 1.1/DXF/EPS/PDF-vector codecs & 256 ROP3 blits |
| `src/interop/` | **10,051** | 11,863 | 7 | Clean-room DOCX, ODT, RTF, XeLaTeX (`kotex`), and EPUB 3.3 interoperability exporters |
| `src/pdf_import/` | **8,214** | 10,465 | 8 | Pure-Rust PDF 1.4–1.7 parser (`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`), interpreter & reconstructor |
| `src/validator/` | **7,207** | 9,670 | 11 | Structural, KS X 6101 schema, `public-official` (Korean Gov), WCAG 2.1 `accessibility`, auto-fix & SARIF diagnostics |
| `src/dx/` | **5,392** | 7,066 | 6 | High-level DX facade, split-run-safe template engine, builder & diagnostic helpers |
| `src/*.rs` *(root)* | **3,413** | 3,764 | 5 | 42-subcommand `main.rs` CLI, 64-export `wasm_api.rs`, `units.rs`, `error.rs`, `lib.rs` |
| `src/mcp/` | **3,007** | 3,632 | 1 | Built-in MCP JSON-RPC 2.0 stdio server (57 tools) |
| **Core Engine Total (`src/`)** | **607,441** | **895,167** | **740** | Zero `unsafe` in core, `wasm32`-safe, zero C/C++ dependencies |
| `tests/` | — | **26,005** | **10** | 10 integration & Campaign 1–2 regression suites (**231 integration tests**) |
| **Grand Total (`.rs`)** | **607,441** | **921,172** | **750** | **2,009 / 2,009 tests PASS**, 0 clippy warnings (native + `wasm32`) |

</details>

## Documentation

- [docs/CLEANROOM_SPEC.md](docs/CLEANROOM_SPEC.md) — Clean-room engineering principles and subsystem capability matrix
- [docs/PIXEL_PARITY_REPORT.md](docs/PIXEL_PARITY_REPORT.md) — Wave 22 visual pixel-diff oracle tables, 211-file corpus & release benchmarks
- [docs/CLEANROOM_AUDIT.md](docs/CLEANROOM_AUDIT.md) — Provenance verification, module-by-module LOC accounting, dependency hygiene & release sign-off
- [CHANGELOG.md](CHANGELOG.md) — Release history (`0.3.0` Campaign 1–2 Waves 1–22)
- [CONTRIBUTING.md](CONTRIBUTING.md) — Clean-room contribution rules and local CI verification checklist
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — Contributor Covenant 2.1 community standards
- [SECURITY.md](SECURITY.md) — Security hardening scope and private vulnerability disclosure
- [THIRD_PARTY.md](THIRD_PARTY.md) — Third-party Rust & TypeScript dependency notices and licenses

## Bug Reports

This is a personal open-source project. **GitHub Issues are used strictly for reproducible bug reports** (crashes, parse/serialization errors, rendering regressions, and CLI/WASM/MCP defects). Please submit bug reports using the [Bug Report template](https://github.com/AquilaXk/hwp2x/issues/new?template=bug_report.yml) ([`.github/ISSUE_TEMPLATE/bug_report.yml`](.github/ISSUE_TEMPLATE/bug_report.yml)).

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [THIRD_PARTY.md](THIRD_PARTY.md) for third-party dependency licenses.
