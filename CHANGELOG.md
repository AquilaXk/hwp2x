# Changelog

All notable changes to **`hwp2x`** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Tracked Sample Corpus & Integrity Manifest (`fixtures/samples/`):** Added 20 self-authored, deterministic `Apache-2.0` fixtures (`167,090 B` total: 14 valid across HWP 5.0, HWP 3.x, HWPX, HML, encrypted HWP5/HWPX, distribution ViewText, charts/shapes, and PDF; 6 fail-closed malformed fixtures) pinned by SHA-256 and byte size in `fixtures/samples/MANIFEST.sha256.tsv` and regenerated cleanly via `examples/gen_tracked_fixtures.rs`.
- **Automated Hygiene, API Snapshot, SemVer & Regression Gates:** Added `scripts/hygiene_audit.py` (lexer-aware Rust production safety audit, `#![forbid(unsafe_code)]`, 0 prod `unwrap`/`expect`/`panic!`, brand/AI-trace hygiene, strict manifest verification), `scripts/public_api_snapshot.py` (stable-toolchain `RUSTC_BOOTSTRAP=1` rustdoc JSON snapshot guard), `scripts/run_semver_checks.sh` (3-tier baseline `cargo-semver-checks`), `deny.toml`, `.semgrepignore`, `PROVENANCE.md`, and `.github/workflows/regression.yml`.
- **CI Upgrades (`.github/workflows/ci.yml`):** Added `msrv-check` (Rust 1.88.0), `RUSTFLAGS="-D warnings"` on native lint/test/MSRV jobs, tracked-corpus enforcement (`HWP2X_REQUIRE_CORPUS=1`), tracked `visual_diff_corpus.sh` gate, `multipage_report.hwp` release benchmark summary, and graceful `SONAR_TOKEN` skip handling for unconfigured forks/PRs.

### Changed
- **Encapsulated Public Crate API (`src/lib.rs`):** Reduced top-level crate exports from `25,421` to **285** public items (`-98.9%`) with internal submodules scoped to `pub(crate)` and enforced via `docs/api/public-api.snapshot.txt`.
- **Zero Production `unwrap()` / `expect()` / `panic!`:** Eliminated all production panic sites across `src/` in favor of fallible `Result`/`Option` handling and explicit bounds checks.
- **Dead Module Pruning:** Removed unused legacy `*_pro` modules and tightened workspace Clippy/Rust lint configuration in `Cargo.toml`.

## [0.3.0] - 2026-12-25

Campaign 1 & Campaign 2 milestone release delivering pure-Rust core architecture, zero `unsafe` in core, `wasm32`-safe packaging, zero Clippy warnings (native + `wasm32`), full cross-format HWP 5.0 / HWP 3.x / HWPX / HML / PDF round-trip pipelines, and expanded CLI, MCP, and WASM surfaces.

### Added

#### Campaign 2 — Full-Scale Engine, OpenType Shaping, Query v4, Editor Core, Interop & Packaging
- **Pure-Rust OpenType Shaping, Fonts & Micro-Typography:**
  - Pure-Rust OpenType GSUB/GPOS/USE/Indic/Arabic/Old Hangul/MATH shaper, variable fonts (`gvar`, `COLR`, `sbix`), CFF/WOFF/WOFF2, PANOSE-10, auto-hinter, SDF/MSDF glyph fields, and Liang hyphenation.
  - Full UAX #9 BiDi, UAX #14/#24/#29/#50/#51, CJK squeeze, HWP micro-typography (`aki`/`yakumono`), optical protrusion/Hz justification, vertical `tategaki` + `tate-chu-yoko`, Ruby/Dutmal, drop caps, and HWP numbering/fields/Book TOC/Korean Index/StyleRef.
- **Advanced Layout, Tables, Floats & Pagination:**
  - `LayoutEngineV2` with Knuth-Plass line breaking, dynamic-programming continuous-flow pagination, incremental relayout, grid composer/spreads, and column balancing.
  - Active-Set QP table width/height solver, Fenwick grid, ARIA table semantics, split-header/nested table solver, table styles/zones, data-bars, icon-sets, sparklines, and diagonal headers.
  - STR R-Tree 2D float placement solver, polygonal text wrapping, and alignment guides.
- **2D/3D Vector Graphics, Equations, Charts, Paint IR v2 & 9 Backends:**
  - 12-plane Paint IR v2 compositor (`PaintDocument`/`LayerNode`/`PaintCommand`), Retained Merkle Scene + SAH BVH, 256×256 `TileGrid`, Skyline `GlyphAtlas`, bytecode `DisplayList`, and zero-copy **`H2GPU1`** WebGPU/WebGL2 binary wire stream.
  - 256-level anti-aliased 2D rasterizer, 16-bit HDR compositor/EWA resampling, tile-parallel PNG & WebP-VP8L encoders, Lanczos resampling, 2D vector stroker/tessellator/mesh, Martinez-Rueda-Feito sweepline boolean ops & Bezier clipping, Tiller-Hanson offset & calligraphic brush, SVG/DrawingML filter DAG.
  - 80+ preset shapes & 3D effects, WordArt-24/3D/themes, SmartArt/A* router, Sugiyama DAG/Mindmap/BPMN diagrams, SVG 1.1 / DXF / EPS / PDF-vector importers, and 256 ROP3 blits.
  - Bidirectional equation engine across HWP Equation Script v6.0, LaTeX, Presentation MathML, OMML, OpenType MATH, Typst, AsciiMath, and SymPy with TeX visual/speech output.
  - Extended 18+ OOXML/OLE, 3D & statistical/treemap charts with Wilkinson ticks, regression/trendlines, and theme/HSL transforms.
  - **PDF/A-2b/3b, PDF/UA-1, PDF/X-4 & Prepress:** 10-table TrueType & CFF `CIDFontType2` subsetting, XObject/stream optimization, interactive `/Outlines`/`/OCG`/`/PageLabels`/AcroForm/R6, PAdES/Exc-C14N primitives, ICC/3D-LUT/halftone/spot colors, PDF linearization, preflight validator, and `print_engine` imposition/tiling.
  - **Streaming SVG 2.0 & Web/EPUB Publishing:** Deduplicated ARIA SVG 2.0, zero-CDN standalone viewer, and W3C EPUB 3.3 OCF + MathML publisher.
  - **Interoperability Exporters (`src/interop/`):** Pure-Rust **DOCX**, **ODT**, **RTF**, **XeLaTeX (`kotex`)**, and **EPUB 3.3** export (`interop-export` CLI & MCP tools).
- **WYSIWYG Editor Core, Query Optimizer v4, AI/RAG, Scripting & Analytics:**
  - **WYSIWYG Editor Core:** PieceTable + WAL + Swiss-interner kernel, Korean IME composition, HWP keymaps, Korean orthography/spacing linter, Josa/Korean NLP, and YATA/RGA CRDT + OT real-time collaboration.
  - **Query Optimizer v4 & Corpus Search:** Roaring BitSet, B-Tree, RadixTrie/Choseong Hangul index, W-TinyLFU cache, declarative **HQL**, Korean stemmer, Myers/BK-tree fuzzy matching, and **Sharded BM25F Block-Max WAND** multi-document corpus search.
  - **120+ Formula Functions & Forms:** Expanded Kahn-DAG formula library (**120+ functions**), pivot tables, conditional formatting, and interactive `FormRuntime` with ISO 19444 XFDF extract/fill/flatten.
  - **AI/RAG, Scripting, DX & Forensics:** Layout-aware hierarchical RAG JSONL chunker, sandboxed `HwpScript` bytecode VM (deterministic fuel/memory caps), DX facade & split-run-safe template engine, Patience+Myers 3-way AST diff/merge (`.h2mp`), LPT batch DAG pipeline, readability/TextRank/SARIF diagnostics, KS X 6101 schema & Korean Gov auto-fix, pure-Rust AEAD crypto, CFB slack/polyglot forensics & defragmenter, surgical HWP5/HWPX patchers, and reproducible ZIP/LZ4 serialization.
  - **Perceptual Visual Diff Engine:** Wang-Bovik SSIM, 5-scale MS-SSIM, GMSD, CIEDE2000, AA-aware YIQ, clustered diff regions, and Turbo heatmap PNGs (`diff-visual` / `hwp_visual_diff`).
- **Expanded CLI, MCP, WASM & Release Packaging:**
  - **42 CLI subcommands** (adding `hql`, `rag`, `template`, `auto-fix`, `forensics`, `epub`, `diff-visual`, `defrag`, `diff-ast`, `script`, `corpus-search`, `interop-export`).
  - **57 MCP JSON-RPC 2.0 tools** over stdio.
  - **64 WASM exports** (54 `HwpDocument` methods + 10 stateless pipelines) verified by Node WASM E2E tests (`scripts/test_wasm_node.mjs`) alongside the local `hwp2x-studio` Vite/TypeScript playground.
  - **CI/CD & Release Automation:** `.github/workflows/ci.yml` (`rustfmt`, native + `wasm32` `clippy -D warnings`, `cargo test --all-targets` + `--doc`, WASM + Node E2E + `hwp2x-studio`, visual/determinism gate, bench summary) and tag-triggered `.github/workflows/release.yml` (4-platform CLI archives, standalone WASM web tarball, crates.io publish).

#### Campaign 1 — Lossless IR, Crypto, PDF Importer, Metafiles, Charts & Paint IR v2 Foundation
- **General-Purpose `hwp2x` Engine Identity & Open-Source Governance:** Apache-2.0 `LICENSE`, bug-report-only `.github/ISSUE_TEMPLATE/bug_report.yml` (`blank_issues_enabled: false`), `CONTRIBUTING.md`, `SECURITY.md`, and bilingual `README.md` / `README.ko.md`.
- **Lossless Unified Document IR & 4-Format Round-Trip:** `DocInfoSeal`, `UnknownPreservation`, 18 `BorderLineStyle` variants, 7-script `FaceName`/PANOSE, `SectionDef` (unequal columns, master pages, line numbering, Track Changes), `RichTable` / `RichShapeObject` / `FormObject`, HWP 5.0 `RecordCursor`/`EQEDIT`/`gso `, HWPX ODF 1.2 PBKDF2 + AES-128/256-CBC crypto, HML XXE/DTD/control-char preflight, and full HWP 3.x reader/writer (32 special controls, Johab/KSC 5601 Hanja, tables).
- **Pure-Rust PDF 1.4–1.7 Importer (`hwp2x import-pdf`):** Classic xref & `/XRef`/`/ObjStm`, `Flate` (+ PNG Paeth & TIFF predictors), `LZW` (`EarlyChange` 0/1), `ASCIIHex`, `ASCII85`, `RunLength`, `/ToUnicode` CMap, `Editable` & `Fidelity` reconstruction, and `PdfResourceProfile` resource caps.
- **MS-WMF / MS-EMF / EMF+ & 18-Family OOXML Charts:** Pure-Rust 45+ WMF opcodes, EMF/EMF+ vector GDI engine, and 18 OOXML/OLE chart families.
- **CQRS Core, `doclang`/OTSL, 105 `hwpctl`, Security & Validation:** Transactional CQRS core, 65+ `EditCommand`s, `doclang` DSL / OTSL export, 105 `hwpctl` actions, threat/PII/BiDi/prompt-injection scanners, redaction/sanitization, and Structural / `public-official` (GOV) / WCAG 2.1 `accessibility` validator.

### Fixed
- **HWP 3.x Table Serialization (`src/serializer/hwp3.rs`):** Fixed 84-byte box header offsets (`cell_count` & `box_type` at `80..84`, 27-byte cell geometry descriptors, trailing 43-byte caption sentinel).
- **Equation Parser Depth Guard & `LSUB`/`LSUP` Precedence (`src/renderer/equation/parser.rs`):** Guaranteed monotonic token progress at `MAX_PARSE_DEPTH` (64) and accurate pre-script attachment for both prefix and postfix `LSUB`/`LSUP`.
- **HWP 5.0 `PARA_SHAPE` Unit Normalization (`src/parser/hwp5/docinfo.rs`, `src/serializer/hwp5/docinfo.rs`):** Normalized `margin_left`, `margin_right`, `indent`, `space_before`, and `space_after` between legacy 2× (`1/14400 in`) and 1× `HwpUnit` (`1/7200 in`) for consistent HWP5 ↔ HWPX cross-format parity.

## [0.2.0] - 2026-12-20

### Added
- **Deterministic WASM-Safe MS-CFB v3 Writer (`CleanCfbWriter`):** Full binary HWP 5.0 round-trip writing inside WebAssembly without OS filesystem dependencies.
- **Format & Media Parity:** HWP 5.0 `ViewText` AES-128-ECB distribution stream decryption, initial HWP 3.x Johab support, shapes/pictures/footnotes/endnotes, Windows EMF vector parser, and OOXML Chart rendering.
- **High-Fidelity Renderers & Validator:**
  - TTF glyph metrics (`ttf-parser`), anti-aliased PNG software rasterizer (`tiny-skia`), and deterministic byte-reproducible Unicode PDF 1.4 export (`--text-as-paths`).
  - DVC-compatible structural & formatting validator (`default` and `public-official` profiles).
- **WASM & Studio Playground:**
  - `wasm-bindgen` `HwpDocument` API and Node.js WASM end-to-end test suite (`scripts/test_wasm_node.mjs`).
  - Shared Canvas2D 4-plane Paint IR replayer, `hwpctl` 30-action bridge (`hwp2x-shared`), and Vite Studio web playground (`hwp2x-studio`).
- **Expanded MCP Server:** Built-in JSON-RPC 2.0 Model Context Protocol server exposing 18 document inspection, editing, validation, conversion, and rendering tools.

## [0.1.0] - 2026-12-20

### Added
- **Standalone Core Architecture:** Unified Document IR (`HwpUnit`, `ColorRef`, DocInfo, Sections, Paragraphs, Tables, Equations, Fields) with zero legacy/proprietary code dependencies.
- **Core Parsers & Serializers:** Initial HWP 5.0, HWPX (KS X 6101 / OWPML), and HML (HWPML 2.91) read/write support.
- **CQRS Document Core:** Command/query separation with Undo/Redo history, table formula calculation, and `hwpctl` compatibility surface.
- **Layout, Paint IR & Initial Tooling:** 4-plane `PageLayerTree` v1 + Text IR v2 glyph outline sidecar, pagination & vertical writing layout engine, layered SVG renderer, Markdown/HTML exporters, CLI, and initial MCP server.
