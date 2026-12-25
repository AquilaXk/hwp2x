# `hwp2x` Clean-Room Visual Parity & Release Performance Report (Wave 3 → Wave 22)

**Project:** **`hwp2x`** (`https://github.com/AquilaXk/hwp2x`, v0.3.0, Apache-2.0)  
**Verified Commit:** `215fe1c` (Campaign 2 Final — Wave 22)  
**Verification Date:** 2026-12-25  
**Methodology:** Strict black-box visual oracle & corpus verification. Zero external implementation source files were inspected, copied, or translated. Reference PDFs (`pdftoppm -png -r 96`, Poppler 24.02.0) and real Hancom `.hwp` / `.hwpx` / `.hml` files were used strictly as black-box input/output oracle artifacts via `./scripts/visual_diff_corpus.sh` and `./target/release/hwp2x render-diff`.

---

## 1. Executive Summary & Build Gate Verification

| Gate | Command / Artifact | Wave 3 Verified | Wave 10 Verified | Wave 22 Verified (`215fe1c`, Final) |
| :--- | :--- | :--- | :--- | :--- |
| **Formatting** | `cargo fmt --all -- --check` | PASS | PASS | **PASS** (clean, exit 0 across 750 `.rs` files) |
| **Static Analysis / Lint** | `cargo clippy` (native `--all-targets` + `wasm32 --lib --features wasm -D warnings`) | 0 warnings | 0 warnings | **PASS — 0 warnings** (native 1.42s & `wasm32` 0.41s) |
| **Rust Unit, Integration & Doc Tests** | `cargo test --all-targets` + `cargo test --doc` | 149 / 149 | 441 / 441 | **PASS — 2,009 / 2,009** (1,775 lib + 231 integration across 10 suites + 3 doc; 1 doc ignored) |
| **WASM, Studio & npm Packages** | `./scripts/build_all.sh` + `npm pack --dry-run` + Node 22 ESM | — | 12 / 12 E2E | **PASS — 20 / 20 Node WASM E2E** (`hwp2x` CLI `22.14 MiB`, `hwp2x_bg.wasm` `9.96 MiB` / `3.01 MB` gz, `@hwp2x/core@0.3.0` `3.0 MB` / 19 files, `@hwp2x/editor@0.3.0` `6.9 kB` / 5 files) |
| **Hancom Viewer PDF Oracle (20 pages)** | `pdftoppm` 96 DPI vs `export-png` (`<= 2.0%`) | 19 / 20 <= 2.0% | 20 / 20 <= 0.85% | **20 / 20 PASS (100%)** — `0.142% – 0.845%`, avg **`0.271%`**, avg SSIM **`0.9890`** (`0.9690–0.9959`) |
| **40 Real HWP5 ↔ HWPX Pairs** | `./scripts/visual_diff_corpus.sh` (`<= 2.0%`) | 37 / 40 (avg `0.729%`) | 40 / 40 (avg `0.052%`) | **40 / 40 PASS (100%)** — `0.000% – 1.235%`, avg **`0.052%`**, avg SSIM **`0.9988`** (`0.9763–1.0000`) |
| **Self HWP5 ↔ HWPX Round-Trip** | `init-sample` → `convert` → `render-diff` (96 & 120 DPI) | `1.596%` | `0.000%` | **`0.000%` mismatch** (0 / 1,394,172 px @ 120 DPI, **SSIM `1.0000`**, MAE `0.000`) |
| **Self HWP5 → PDF → HWPX Round-Trip** | `export-pdf` → `import-pdf --profile fidelity` (`<= 2.0%`) | `4.040%` *(OVER)* | `1.817%` | **`1.817%` mismatch** (**SSIM `0.9374`**, MAE `1.758`, **PASS**) |
| **Deterministic PDF Export** | `export-pdf --text-as-paths` × 2 + `cmp -s` | PASS | PASS | **PASS** (byte-identical on `sample.hwp` `d335a602…4ac9` & `biz_plan.hwp` `3e86335b…25d0`) |
| **211-File Black-Box Corpus** | `hwp2x corpus-test --render-svg` | 209 / 209 OK | 209 / 209 OK | **209 / 209 unencrypted OK**, 2 encrypted skipped, **0 failures/panics** (`2,511.30 ms`, 4 workers) |
| **Wave 21 CLI Smoke Suite (7/7)** | `capabilities`, `hql`, `rag`, `forensics`, `epub`, `diff-ast`, `interop-export` | — | — | **7 / 7 PASS** (all 5 `interop-export` targets `docx`/`odt`/`rtf`/`latex`/`epub` verified) |
| **Public Surface** | `hwp2x capabilities` / MCP / WASM | 24 CLI / 19 MCP | 30 CLI / 35 MCP | **42 CLI commands / 57 MCP tools / 64 WASM exports / 105 `hwpctl` ops / 120+ formulas / 9 backends** |

---

## 2. Black-Box Visual Pixel-Diff Results (`hwp2x render-diff` @ 96 DPI)

All PNG comparisons below were executed at **96 DPI** using `./scripts/visual_diff_corpus.sh` with a hard pass gate of **`<= 2.0%` pixel mismatch** via `hwp2x render-diff` (exact RGBA pixel mismatch %, MAE on 0..255, RMSE, PSNR, and block-wise 8×8 luminance SSIM).

### 2.1 Real Hancom Viewer Reference PDF Oracle Pairs (`pdftoppm -png -r 96` vs `hwp2x export-png`)

| Source Document | Reference Oracle PDF (Hancom Output) | Pages (Ours/Ref) | Wave 3 Mismatch % | Wave 22 Mismatch % | Wave 22 8×8 SSIM | Wave 22 MAE | Gate (`<= 2.0%`) |
| :--- | :--- | :---: | ---: | ---: | ---: | ---: | :---: |
| `aligns.hml` *(all 16 pages avg; min `0.142%`, max SSIM `0.9959`)* | `aligns-hancom-viewer-macos.pdf` | **16 / 16** | `0.174%` | **`0.174%`** | **0.9924** | 0.201 | **PASS (16/16)** |
| `exambank_math_equations_min.hwp` | `exambank_math_equations_min-2024.pdf` | **1 / 1** | `0.236%` | **`0.267%`** | **0.9876** | 0.345 | **PASS** |
| `formatting_table.hml` | `formatting-table-hancom-viewer-macos.pdf` | **1 / 1** | `2.274%` *(OVER)* | **`0.677%`** | **0.9753** | 0.653 | **PASS** |
| `exambank_math_equations_min.hwpx` | `exambank_math_equations_min-2024.pdf` | **1 / 1** | `0.842%` | **`0.842%`** | **0.9700** | 0.990 | **PASS** |
| `exambank_math_equations_min.hml` | `exambank_math_equations_min-2024.pdf` | **1 / 1** | `0.865%` | **`0.845%`** | **0.9690** | 0.992 | **PASS** |
| **Grand Total (20 Oracle Pages)** | **Hancom Viewer / Hwp 2024 PDFs** | **20 / 20** | **19/20** | **min `0.142%` / avg `0.271%` / max `0.845%`** | **avg `0.9890`** (`0.9690–0.9959`) | — | **20 / 20 PASS** |

### 2.2 All 40 Real Hancom HWP5 ↔ HWPX Cross-Format Pairs (Page 0 @ 96 DPI)

| Group / Key Pair | Pair Count | Wave 3 Mismatch % | Wave 22 Mismatch % | Wave 22 8×8 SSIM | Wave 22 MAE | Gate (`<= 2.0%`) |
| :--- | ---: | ---: | ---: | ---: | ---: | :---: |
| `chart/*/*` *(real OOXML charts in BOTH HWP5 OLE & HWPX ZIP)* | 28 | `0.305%` *(unparsed)* | **`0.000%`** | **1.0000** | 0.000 | **PASS (28/28)** |
| `textbox_tb_table/*` | 8 | `0.034% – 0.068%` | **`0.000%`** | **1.0000** | 0.000 | **PASS (8/8)** |
| `pic2` | 1 | `2.655%` *(OVER)* | **`0.000%`** | **1.0000** | 0.000 | **PASS (1/1)** |
| `hwpx_sample2` *(64 nested tables, 25 pics, 1,515 paras)* | 1 | `8.382%` *(OVER)* | **`0.099%`** | **0.9985** | 0.033 | **PASS (1/1)** |
| `hml/exambank_math_equations_min` | 1 | `0.801%` | **`0.762%`** | **0.9791** | 0.733 | **PASS (1/1)** |
| `HWP5-nopassword-123456` *(417 paras)* | 1 | `8.367%` *(OVER)* | **`1.235%`** | **0.9763** | 1.059 | **PASS (1/1)** |
| **Grand Total (All 40 Real Pairs)** | **40** | **37/40 (avg `0.729%`, SSIM `0.9766`)** | **40/40 (min `0.000%` / avg `0.052%` / max `1.235%`)** | **avg `0.9988`** (`0.9763–1.0000`) | — | **100.0% PASS** |

### 2.3 Clean-Room Self Round-Trip Visual Parity (Page 0 @ 96 DPI & 120 DPI)

| Round-Trip Pipeline | Wave 3 Mismatch % | Wave 10 Mismatch % | Wave 22 Mismatch % | Wave 22 8×8 SSIM | Wave 22 MAE | Gate (`<= 2.0%`) |
| :--- | ---: | ---: | ---: | ---: | ---: | :---: |
| `sample.hwp` → `convert` → `sample.hwpx` (96 & 120 DPI) | `1.596%` | `0.000%` | **`0.000%`** *(0 / 1,394,172 px @ 120 DPI)* | **1.0000** | 0.000 | **PASS** |
| `sample.hwp` → `export-pdf` → `import-pdf --profile fidelity` → `.hwpx` | `4.040%` *(OVER)* | `1.817%` | **`1.817%`** *(under 2.0% gate)* | **0.9374** | 1.758 | **PASS** |

---

## 3. Release-Mode Performance Benchmark Table (Wave 22 — `215fe1c`)

Measured uncontended on the 4-core Linux VM (`target/release/hwp2x`, `--release` profile):

### 3.1 Parallel 211-File Real Black-Box Hancom Corpus (`hwp2x corpus-test --render-svg`)

| Corpus Directory | Total Files | Parsed / Layout / SVG OK | Encrypted Skipped | Failed / Panics | Formats Verified |
| :--- | ---: | :---: | ---: | ---: | :--- |
| `samples/` | 187 | **185 / 185 / 185** | 2 | **0 / 0** | 105 HWP5, 71 HWPX, 7 HML, 2 HWP3 |
| `template/` | 17 | **17 / 17 / 17** | 0 | **0 / 0** | 17 HWP5 |
| `saved/` | 7 | **7 / 7 / 7** | 0 | **0 / 0** | 3 HWP5, 4 HWPX |
| **Grand Total** | **211** | **209 / 209 (100.0%)** | **2** | **0 / 0** | **125 HWP5, 75 HWPX, 7 HML, 2 HWP3** — **`2,511.30 ms`** total (4 workers) |

### 3.2 Steady-State Release Micro-Benchmarks (`./target/release/hwp2x bench --iterations 100 biz_plan.hwp`)

Real-world 6-page business plan document (`biz_plan.hwp`, `33,792 B`, 100 iterations):

| Stage | Wave 22 Verified (`215fe1c`) | Output Size / Speedup | Notes |
| :--- | ---: | ---: | :--- |
| **HWP 5.0 Parse** | **`6.153 ms`** (`6.15 ms`) | `33,792 B` input | Full lossless DocInfo, SecPr & raw-record capture |
| **Cold Pagination & Layout** | **`3.497 ms`** (`3.50 ms`) | 6 pages | Full OpenType shaping, 2D float/table layout & Paint IR v2 |
| **Cached Layout (`LayoutCache` O(1) hit)** | **`0.00007 ms`** (`0.07 µs`) | **`49,900×`** vs cold | Revision-keyed O(1) `LayoutCache` |
| **Query (Linear Scan)** | `296.16 µs` | Baseline | Exact match parity (`linearMatchesIndexed: true`) |
| **Query (Indexed + W-TinyLFU Cache)** | **`1.75 µs`** | **`168.84×`** (`168.8×`) vs linear | `Query Optimizer v4` (Roaring BitSet + RadixTrie) |
| **SVG Export (Page 0)** | **`0.005 ms`** (`5 µs`) | `1,949 B` | Deduplicated Paint IR v2 layered SVG |
| **Pure-Rust PNG Export (96 DPI)** | **`13.869 ms`** (`13.87 ms`) | `56,038 B` | Anti-aliased `tiny-skia` software rasterizer |
| **Deterministic PDF Export (6 pages)** | **`5.714 ms`** (`5.71 ms`) | `988,154 B` | Byte-reproducible (`cmp -s` SHA-256 verified) |

### 3.3 Wave 21–22 CLI Pipeline Smoke Verification (7/7 PASS)

| Command | Verified Output (`215fe1c`) |
| :--- | :--- |
| `hwp2x capabilities` | `v0.3.0`, **42** CLI / **57** MCP / **105** `hwpctl` / **9** backends |
| `hwp2x hql` | 26 hits, BM25 top-3 ranked in `8.2 µs` |
| `hwp2x rag` | 34 hierarchical JSONL chunks (`35,941 B`) |
| `hwp2x forensics` | `Hwp5Ole2` container audit, Shannon entropy `6.529` |
| `hwp2x epub` | Valid 8-entry W3C EPUB 3.3 OCF archive (`12,219 B`), contrast ratio `5.98` |
| `hwp2x diff-ast` | 22 AST patch ops (`1,491 B` `.h2mp`) |
| `hwp2x interop-export` | All 5 formats OK: `docx` (`9,667 B`), `odt` (`7,323 B`), `rtf` (`59,921 B`), `latex` (`12,321 B`), `epub` (`5,934 B`) |

---

## 4. Wave 22 Final Release Sign-Off

- [x] **All 7 CI Mirror Gates GREEN (`215fe1c`):** `cargo fmt`, native + `wasm32` `cargo clippy -D warnings` (0 warnings), `cargo test --all-targets` + `--doc` (**2,009 / 2,009 PASS**), `./scripts/build_all.sh` (native CLI `22.14 MiB` + `hwp2x_bg.wasm` `3.01 MB` gz + **20/20 Node WASM E2E** + `hwp2x-studio` + `@hwp2x/core@0.3.0` + `@hwp2x/editor@0.3.0`), `visual-and-determinism-gate` (`0.000%` @ 120 DPI + byte-identical PDF + validators + `scan-threats` + 7/7 Wave 21 CLI smoke tests), 211-file real corpus (**209/209 OK**) + visual oracle (**20/20 PDF oracle** + **40/40 HWP5↔HWPX** + **2/2 self round-trips** ALL `<= 2.0%`), and release benchmarks.
- [x] **npm & GitHub Release Readiness:** `npm pack --dry-run` + Node 22 ESM smoke tests PASS for both `@hwp2x/core@0.3.0` (`3.0 MB` packed, 19 files) and `@hwp2x/editor@0.3.0` (`6.9 kB` packed, 5 files); 6/6 `.github/**/*.yml` YAML-valid; Apache-2.0 `LICENSE` byte-identical across root and npm packages; bug-report-only `.github/ISSUE_TEMPLATE/`; 0 external repo/legacy brand strings; 0 broken local doc links.
- [x] **Remaining Scope Boundary:** Legacy HWP 3.x encrypted stream decryption (`HWP3-password-123456.hwp`) remains gracefully detected with exit `3` (HWP 5.0 AES-CBC, distribution AES-128, and real Hancom HWPX ODF 1.2 PBKDF2+AES-256-CBC decryption are all implemented and verified).
