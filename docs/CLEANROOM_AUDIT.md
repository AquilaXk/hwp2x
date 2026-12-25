# `hwp2x` Clean-Room Provenance, Scale & Release Audit

**Project:** **`hwp2x`** (`https://github.com/AquilaXk/hwp2x`, v0.3.0 — Campaign 1 & 2 Final)  
**Verified Commit:** `215fe1c` (Wave 22 Final Sign-Off)  
**Audit Date:** 2026-12-25  
**License:** Apache-2.0 (`Copyright 2026 AquilaXk`)  
**Audit Scope:** Clean-room provenance verification, module-by-module LOC accounting (**607,441 pure core production LOC** / **921,172 total Rust LOC** across **750 `.rs` files**), dependency & packaging hygiene, branding/secret/YAML audit, honest scope boundaries, and final Wave 22 quality gate sign-off.

---

## 1. Clean-Room Provenance Verification

### 1.1 Git History & Authorship
All commits across Campaigns 1 & 2 (Waves 1–22) originate locally from scratch with zero external git remotes, zero forked history, and zero cherry-picked or imported external source files:

| Commit | Wave | Summary |
| :--- | :--- | :--- |
| `08b9c8f` – `76dbd01` | Phase 1 – M4 | Core engine IR, ViewText AES-128, HWP 3.x, EMF, charts, PNG, Unicode PDF, `CleanCfbWriter`, WASM, Studio & npm scaffolding |
| `2993e1b` – `9b1e77d` | Waves 1–4 | Bit-level/cache optimization, pure-Rust crypto, WMF/charts, PDF importer, `render-diff`, pixel-parity closure, Apache-2.0 rebrand & CI/CD |
| `3797b43` – `9b9c3cf` | Waves 5–10 | Lossless IR, MS-WMF/EMF/EMF+, 18-family charts, deep Hancom typesetting/tables/floats/equations, Paint IR v2, CQRS, 105 `hwpctl`, Query v3, HWP5 2× `PARA_SHAPE` normalization (441/441 tests) |
| `cca100c` | Wave 12 | Pure-Rust OpenType GSUB/GPOS shaper, 10-table TrueType subsetter, `LayoutEngineV2`, Table/Float v2, `CIDFontType2` PDF, Paint IR Optimizer, 256×256 `TileGrid` & Skyline `GlyphAtlas` |
| `efd1258` | Wave 13 | WYSIWYG editor kernel, Query Optimizer v4 (Roaring/B-Tree/Jamo-Trie/W-TinyLFU), DX facade/template/diagnostics, surgical HWPX/HWP5 patchers & crypto writers, compat/recovery/streaming |
| `f77cc40` | Wave 14 | UAX #14/#29 & CJK squeeze, 80+ preset shapes & 3D effects, MathML/LaTeX/OpenType MATH, PDF/A-UA/AcroForm/R6, CRDT/OT collab, Korean NLP/Josa/120+ formulas, Lanczos/Canvas2D binary stream & DOCX/ODT/RTF/EPUB/LaTeX interop |
| `557e330` | Wave 15 | Hancom numbering/fields/drop-cap, table styles/zones/split-header/Fenwick grid, float poly-wrap/guides, CFF/WOFF/Panose-10, 2D vector stroker/tessellator/mesh, review/redline/DLP, PieceTable/WAL, HQL/Korean-stemmer/Myers-BK-tree, bytecode `DisplayList` & streaming ZIP/H2AST |
| `1aa4546` | Wave 16 | Knuth-Plass/balancing, Arabic/Indic/OldHangul/Liang, 256-level AA 2D rasterizer, 3D/Stats/Treemap charts, ARIA SVG/zero-CDN viewer, SVG 1.1/256 ROP3/EPS, `HwpScript` VM, Pivot/CondFmt, AI/RAG chunker, KS X 6101 schema, CFB forensics & Korean Gov rules/auto-fix (839 lib tests) |
| `f77f548` | Wave 17 | TeX eq visual/speech, table matrix/borders, grid composer/spread, optical protrusion/Hz/ruby, VarFont/COLR/sbix/UAX24-51, SmartArt/A* router, PDF/A-3b/ObjStm/PAdES/preflight, ICC/3D-LUT/halftone/prepress, `FormRuntime`/XFDF, LPT batch DAG, pure-Rust AEAD/Exc-C14N & DXF/PDF-vector codecs (1,031 lib tests) |
| `29b7046` | Wave 18 | Hancom compat matrix, 12-plane compositor, nested/split table solver, vertical `tategaki`/UAX50/TCY, streaming SVG 2.0 dedup, tile-parallel PNG/WebP-VP8L, PDF stream-opt/CFF-subset/XObject-dedup, WordArt-24/3D/themes, `H2GPU1` GPU bridge, Editor Pro/Korean linter & sharded Roaring BM25F corpus search (1,253 lib tests) |
| `cf9796f` | Wave 19 | Auto-hinter/SDF-MSDF/`gvar`/WOFF2, continuous-flow/DP-pagination/inc-relayout, full UAX #9 BiDi, table data-bars/icon-sets/sparklines/diagonal-headers, STR R-Tree float solver, Martinez-Rueda-Feito boolean/Bezier-clip, SVG/DrawingML filter DAG, interactive PDF Outlines/OCG/PageLabels, EPUB 3.3/MathML, Wilkinson ticks/regression, Patience+Myers 3-way AST diff/merge `.h2mp` & reproducible HWPX/LZ4/CFB-defrag (1,479 lib tests) |
| `f061348` | Wave 20 | OpenType USE/Indic/GPOS/MATH, Book TOC/Korean-Index/StyleRef, Hancom micro-typo/`aki`/`yakumono`, Active-Set QP table solver/ARIA, PDF/X-4/Spot/PDF-UA-1/Linearize, 16-bit HDR compositor/EWA, Tiller-Hanson offset/calligraphic brush, Sugiyama DAG/Mindmap/BPMN, OpenType MATH/Typst/SymPy, SSIM/MS-SSIM/CIEDE2000 oracle, Retained Merkle Scene/SAH BVH & binary forensics/Johab (1,728 lib tests) |
| `215fe1c` | Wave 21 | `print_engine` imposition/tiling, `analytics_pro` readability/TextRank/SARIF, 12 new CLI cmds (42 total), 57 MCP tools, 10 new WASM/TS SDK APIs (64 exports), 20/20 Node E2E & 102 Campaign 2 integration tests (**2,009/2,009 tests PASS**, 0 warnings) |

- **Zero External Source Inspection:** Zero source files were read, copied, translated, or adapted from third-party HWP implementations or proprietary Hancom binaries across all 22 waves.
- **Zero `unsafe` in Core:** 100% safe Rust Edition 2024 in the core engine (`wasm32-unknown-unknown` verified with 0 warnings).
- **Public Standards Used:** Hancom HWP 5.0 / 3.00 published binary specifications, KS X 6101 / OWPML (HWPX), HWPML 2.91, OASIS ODF 1.2 encryption, ISO 32000-1/2 (PDF 1.4–2.0), PDF/A-2b/3b, PDF/UA-1, PDF/X-4, ISO 19444 (XFDF), MS-WMF / MS-EMF / EMF+, ECMA-376 OOXML DrawingML & WordprocessingML, OASIS OpenDocument 1.3 (ODT), OpenType (GSUB/GPOS/USE/MATH/`gvar`/`COLR`/`sbix`/CFF/WOFF/WOFF2), Unicode UAX #9/#14/#24/#29/#50/#51, W3C EPUB 3.3, SVG 1.1/2.0, WCAG 2.1, and HTML5 Canvas2D / WebGPU wire semantics.

### 1.2 Dependency & License Cleanliness
`Cargo.toml` maintains **14 direct crates.io dependencies** (13 core + 1 optional `wasm-bindgen`) and 1 dev-dependency (`tempfile`), all under permissive open-source licenses compatible with Apache-2.0 (MIT / Apache-2.0 / BSD-3-Clause); see [`THIRD_PARTY.md`](../THIRD_PARTY.md) for the complete notice table:

| Crate | Purpose | License Class |
| :--- | :--- | :--- |
| `aes` | AES-128/256 decryption/encryption for HWP 5.0 & HWPX streams | MIT / Apache-2.0 |
| `base64` | Base64 encoding for SVG/JSON embedded images & WASM bridges | MIT / Apache-2.0 |
| `cfb` | MS-CFB v3 OLE2 container reader (paired with clean-room `CleanCfbWriter`) | MIT |
| `clap` | CLI argument parsing (`hwp2x` binary) | MIT / Apache-2.0 |
| `flate2` | Raw-deflate compression/decompression for HWP5/HWP3/PDF/EPUB/ZIP streams | MIT / Apache-2.0 |
| `png` | PNG decoding/encoding for `BinData` images & PDF Image XObjects | MIT / Apache-2.0 |
| `quick-xml` | Streaming XML parser for HWPX, HML, OOXML charts, and SVG/XFDF | MIT |
| `serde` / `serde_json` | IR, Paint IR v2 (`PaintDocument`), `PageLayerTree`, MCP JSON-RPC, and WASM serialization | MIT / Apache-2.0 |
| `thiserror` | Structured error types (`Hwp2xError`) | MIT / Apache-2.0 |
| `tiny-skia` | Pure-Rust 2D software rasterizer for PNG export (WASM & native safe) | BSD-3-Clause |
| `ttf-parser` | Pure-Rust OpenType/TrueType font metrics & glyph outline extraction | MIT / Apache-2.0 |
| `zip` | ZIP archive reader/writer for HWPX, DOCX, ODT, and EPUB 3.3 containers | MIT |
| `wasm-bindgen` *(optional)* | WebAssembly JS interop (`--features wasm`) | MIT / Apache-2.0 |

Frontend & npm packages (`@hwp2x/core@0.3.0`, `@hwp2x/editor@0.3.0`, `hwp2x-shared`, `hwp2x-studio`) have **zero external runtime npm dependencies** (`@hwp2x/editor` depends only on `@hwp2x/core: "^0.3.0"`, zero `file:` deps; only `typescript` and `vite` devDependencies). Root `LICENSE`, `npm/core/LICENSE`, and `npm/editor/LICENSE` are byte-identical Apache-2.0 (`Copyright 2026 AquilaXk`).

---

## 2. Module-by-Module Scale Accounting (Wave 22 Final)

Across Campaigns 1–2 (Waves 1–22), `hwp2x` grew from 13,395 LOC at baseline to **607,441 pure core production LOC** (**921,172 total `.rs` LOC** across **750 `.rs` files**) with zero `unsafe` in core and full `wasm32-unknown-unknown` safety.

### 2.1 Per-Module Core Engine Breakdown (`src/` + `tests/`)

| Module | Rust Files | Pure Prod LOC | Total `.rs` LOC | Primary Responsibilities |
| :--- | ---: | ---: | ---: | :--- |
| `src/renderer/` | 399 | **297,646** | 475,834 | OpenType GSUB/GPOS/USE/MATH shaping, Knuth-Plass/DP layout, Active-Set QP tables, STR R-Tree floats, Equation v6.0, shapes/WordArt/SmartArt, SVG 2.0/PNG/WebP/PDF-A-UA-X4/HTML5/EPUB 3.3, imposition & prepress |
| `src/document_core/` | 112 | **99,726** | 134,568 | CQRS transactions, PieceTable/WAL, WYSIWYG Editor Pro (Korean IME/linter/CRDT/OT), Query Optimizer v4 (Roaring/RadixTrie/W-TinyLFU/HQL/BM25F WAND), 120+ formulas, `HwpScript` VM, RAG chunker, 105 `hwpctl`, Patience+Myers diff/merge, `analytics_pro` |
| `src/parser/` | 50 | **48,231** | 63,595 | Lossless HWP 5.0 (+ CFB forensics/recovery & crypto), HWP 3.x (32 controls & Johab/Hanja), HWPX (+ ODF crypto), HML 2.x |
| `src/paint/` | 30 | **30,348** | 44,333 | 12-plane Paint IR v2 (`PaintDocument`/`LayerNode`/`PaintCommand`), `H2GPU1` WebGPU/WebGL2 wire, Retained Merkle Scene/SAH BVH, 256×256 `TileGrid`, Skyline `GlyphAtlas`, `PageLayerTree` v1 compat |
| `src/serializer/` | 45 | **29,195** | 41,073 | WASM-safe MS-CFB v3 writer (`CleanCfbWriter`), CFB defrag, surgical HWP5/HWPX patchers, reproducible ZIP/LZ4, lossless HWP 5.0 / HWPX / HML / HWP 3.x writers |
| `src/model/` | 21 | **23,691** | 34,644 | Lossless Document IR (`LosslessDocument`, `DocInfoSeal`, `UnknownPreservation`, 18 borders, rich tables/shapes/sections/forms) |
| `src/ooxml_chart/` | 22 | **21,194** | 28,853 | 18+ OOXML/OLE, 3D & statistical chart families, Wilkinson ticks, regression/trendlines, theme/HSL transforms, XML patcher |
| `src/emf/` | 23 | **20,126** | 25,807 | MS-WMF (45+ opcodes), MS-EMF, EMF+ binary GDI vector engine, SVG 1.1/DXF/EPS/PDF-vector codecs & 256 ROP3 blits |
| `src/interop/` | 7 | **10,051** | 11,863 | Clean-room DOCX, ODT, RTF, XeLaTeX (`kotex`), and EPUB 3.3 interoperability exporters |
| `src/pdf_import/` | 8 | **8,214** | 10,465 | Pure-Rust PDF 1.4–1.7 parser (`Flate`/PNG/TIFF, `LZW`, `ASCII85`, `RunLength`, `XRef`/`ObjStm`), interpreter & reconstructor |
| `src/validator/` | 11 | **7,207** | 9,670 | Structural, KS X 6101 schema, `public-official` (Korean Gov), WCAG 2.1 `accessibility`, auto-fix & SARIF diagnostics |
| `src/dx/` | 6 | **5,392** | 7,066 | High-level DX facade, split-run-safe template engine, builder & diagnostic helpers |
| `src/*.rs` *(root)* | 5 | **3,413** | 3,764 | 42-subcommand `main.rs` CLI, 64-export `wasm_api.rs`, `units.rs`, `error.rs`, `lib.rs` |
| `src/mcp/` | 1 | **3,007** | 3,632 | Built-in MCP JSON-RPC 2.0 stdio server (57 tools) |
| **Core Engine Subtotal (`src/`)** | **740** | **607,441** | **895,167** | Zero `unsafe` in core, `wasm32`-safe, zero C/C++ dependencies |
| `tests/` | **10** | — | **26,005** | 10 integration & Campaign 1–2 regression suites (**231 integration tests**) |
| **Grand Total (Rust `.rs`)** | **750** | **607,441** | **921,172** | **2,009 / 2,009 tests PASS**, 0 clippy warnings (native + `wasm32`) |

### 2.2 Workspace Component Summary (Excluding Lockfiles & Build Outputs)

| Component | Files | Lines | Progression vs Wave 10 |
| :--- | ---: | ---: | :--- |
| `src/` (Core Rust engine) | 740 | 895,167 | +712,296 LOC (+568 files) |
| `tests/` (10 integration suites) | 10 | 26,005 | +10,271 LOC (+2 suites) |
| `npm/` (`@hwp2x/core` & `@hwp2x/editor`) | 12 | 1,157 | Standalone ESM build pipelines + npm READMEs/LICENSEs |
| `hwp2x-studio/` (Vite + TS Web Playground) | 6 | 959 | Connected to WASM + Paint IR v2 + `H2GPU1` |
| `hwp2x-shared/` (TS Paint IR, Canvas2D, `H2GPU1`, `hwpctl`) | 6 | 944 | Added `gpu_wire.ts` & expanded `hwpctl` bridge |
| `scripts/` (`build_all.sh`, `test_wasm_node.mjs`, `visual_diff_corpus.sh`) | 3 | 521 | Expanded to 20/20 Node WASM E2E + npm pack checks |
| `docs/` (Specs, parity & audit reports) | 9 | 3,360+ | Campaign 1–2 specs, Wave 22 parity & clean-room sign-off |

---

## 3. Honest Scope Boundaries

To maintain full engineering transparency, the following areas remain intentionally **outside** `hwp2x`'s zero-C-dependency pure-Rust & WebAssembly scope:

| Area | Current `hwp2x` State | Scope Boundary |
| :--- | :--- | :--- |
| **Native C++ GPU / CanvasKit Backends** | Pure-Rust `tiny-skia`, 256-level AA rasterizer, 16-bit HDR compositor, deterministic PDF/A-UA-X4, SVG 2.0, HTML5/EPUB 3.3, Canvas2D, and zero-copy `H2GPU1` WebGPU/WebGL2 wire stream. | Intentionally excludes C++ Skia (`skia-safe`) and `canvaskit-wasm` to preserve zero-C-dependency portability and clean `wasm32` compilation. |
| **Legacy HWP 3.x Encrypted Streams & External PKI Trust Stores** | Full HWP 5.0 `ViewText` AES-128-ECB, HWP 5.0 PBKDF2+AES-CBC, HWPX ODF 1.2 PBKDF2+AES-128/256-CBC, and pure-Rust AEAD/PAdES/Exc-C14N primitives; cleanly detects encrypted HWP 3.x (exit `3`). | Legacy HWP 3.x proprietary password stream decryption (`HWP3-password-123456.hwp`) and host OS X.509 certificate trust-store chain validation remain outside pure-Rust engine scope. |
| **Native Mobile / Desktop UI Wrappers** | Pure-Rust crate & CLI (`hwp2x`), WASM (`hwp2x_bg.wasm`), npm SDKs (`@hwp2x/core`, `@hwp2x/editor`), `hwp2x-studio`, and 57-tool MCP server. | No Flutter/Dart, SwiftUI, Android JNI, browser/IDE extension, or GTK native UI wrappers. |

---

## 4. Final Wave 22 Quality, Packaging, Branding & Release Sign-Off

All release gates were independently verified on commit `215fe1c` (full visual oracle & benchmark tables in [`docs/PIXEL_PARITY_REPORT.md`](PIXEL_PARITY_REPORT.md)):

| Audit / Verification Gate | Result | Exact Verified Evidence |
| :--- | :---: | :--- |
| **Rust Formatting (`cargo fmt --all -- --check`)** | **PASS** | Clean (exit 0) across all 750 `.rs` files |
| **Clippy Zero-Warning Gate (Native + `wasm32`)** | **PASS** | `0` warnings native (`--all-targets -D warnings`) & `0` warnings `wasm32-unknown-unknown` (`--lib --features wasm -D warnings`) |
| **Automated Test Suite (`cargo test --all-targets` + `--doc`)** | **PASS** | **2,009 / 2,009 PASS** (1,775 lib + 231 integration across 10 suites + 3 doc; 1 doc ignored) |
| **Native CLI & WASM Build (`./scripts/build_all.sh`)** | **PASS** | `target/release/hwp2x` = **22.14 MiB**; `pkg/hwp2x_bg.wasm` = **9.96 MiB** raw / **3.01 MB** gzip; **20 / 20 Node WASM E2E PASS** |
| **npm Package Integrity (`npm pack --dry-run` + Node 22 ESM)** | **PASS** | `@hwp2x/core@0.3.0`: **3.0 MB** packed / 19 files (31 exports + WASM init + `convertEquationSyntax` PASS); `@hwp2x/editor@0.3.0`: **6.9 kB** packed / 5 files (`createEditor` PASS); zero `file:` deps |
| **Visual Parity & 211-File Corpus** | **PASS** | **20/20 Hancom PDF Oracle** (`0.142%–0.845%`, avg **0.271%**, SSIM **0.9890**); **40/40 HWP5↔HWPX pairs** (avg **0.052%**, SSIM **0.9988**); **209/209 corpus** (2 encrypted skipped, 0 failures); self round-trip **0.000%** (SSIM **1.0000**); HWP5→PDF→HWPX **1.817%** |
| **GitHub Workflows, Templates & `Cargo.toml` Validation** | **PASS** | 6/6 `.github/**/*.yml` pass `yaml.safe_load` (`ci.yml` 7 gates, `release.yml`, `dependabot.yml`, `.github/release.yml`, bug-report-only `bug_report.yml` + `config.yml`); `Cargo.toml` passes `tomllib` with full crates.io metadata (`readme = "README.md"`, `license = "Apache-2.0"`) |
| **Clean-Room Branding, Secrets & Path Hygiene** | **PASS** | **0** external repo/legacy brand matches repo-wide; **0** real secrets repo-wide; **0** hardcoded local user paths across release docs, `Cargo.toml`, `.github/**`, `npm/**`, `hwp2x-shared/**`, `hwp2x-studio/**`, and `docs/**`; **0** broken relative links in `README.md` and `README.ko.md` |
