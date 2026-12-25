# `hwp2x` Visual Parity & Release Performance Report

**Project:** **`hwp2x`** (`https://github.com/AquilaXk/hwp2x`, Apache-2.0)  
**Verification Date:** 2026-12-26  
**Methodology:** Fully reproducible, repository-tracked verification against `fixtures/samples/` (`20` self-authored `Apache-2.0` fixtures pinned by SHA-256 in `fixtures/samples/MANIFEST.sha256.tsv`). Every metric below can be reproduced locally and in CI using `python3 scripts/hygiene_audit.py`, `bash scripts/visual_diff_corpus.sh`, `hwp2x corpus-test fixtures/samples/valid --render-svg`, and `hwp2x bench fixtures/samples/valid/multipage_report.hwp --iterations 20`.

---

## 1. Executive Summary & Verification Gates

| Gate | Command / Artifact | Verified Result |
| :--- | :--- | :--- |
| **Hygiene & Corpus Manifest** | `python3 scripts/hygiene_audit.py` | **PASS** — `0` violations; `#![forbid(unsafe_code)]`; `0` prod `unsafe` / `unwrap()` / `expect()` / `panic!`; **20 / 20** fixtures (`167,090 B`) verified |
| **Formatting** | `cargo fmt --all -- --check` | **PASS** — exit `0` |
| **Static Analysis / Lint** | `RUSTFLAGS="-D warnings" cargo clippy --all-targets --all-features -- -D warnings` & `wasm32` clippy | **PASS** — **0 warnings** (native & `wasm32-unknown-unknown`) |
| **Rust Unit, Integration & Doc Tests** | `HWP2X_REQUIRE_CORPUS=1 cargo test --all-targets` + `cargo test --doc` | **PASS — 1,656 / 1,656** (`1,627` lib + `16` `api_stability_and_security` + `5` `tracked_corpus_suite` + `8` doc; `1` doc ignored) |
| **Public API & SemVer Guards** | `python3 scripts/public_api_snapshot.py --check` & `bash scripts/run_semver_checks.sh` | **PASS** — **285** encapsulated public API items (`docs/api/public-api.snapshot.txt`, down `-98.9%` from `25,421`) |
| **WASM & Node E2E** | `cargo build --lib --target wasm32-unknown-unknown --release --no-default-features --features wasm` + `node scripts/test_wasm_node.mjs` | **PASS — 20 / 20 groups** (`hwp2x_bg.wasm`: `9,080,227 B` / `8.66 MiB` raw, `2,903,231 B` / **`2.77 MiB`** `gzip -9`, `wasm-bindgen 0.2.131`) |
| **Tracked HWP5 ↔ HWPX Pairs (96 DPI)** | `bash scripts/visual_diff_corpus.sh` (`<= 2.0%`) | **3 / 3 PASS** — `0.364% – 1.112%` mismatch, SSIM `0.9650 – 0.9996` |
| **Tracked PDF Round-Trip (96 DPI)** | `export-pdf` → `import-pdf --profile fidelity` (`<= 2.0%`) | **2 / 2 PASS** — `distribution_viewtext.hwp` (`0.694%`, SSIM `0.9825`), `legacy_johab.hwp` (`1.578%`, SSIM `0.9466`); `ruled_table_doc.pdf` (`pages=1, tables=1`) |
| **Deterministic PDF Export** | `export-pdf` × 2 + `cmp -s` | **PASS** — byte-identical (`24,140 B` on `sample_demo.hwp`; `--text-as-paths` also byte-identical at `27,870 B`) |
| **Malformed Fail-Closed Suite** | `fixtures/samples/malformed/*` (6 fixtures) | **6 / 6 PASS** — all exit cleanly with code `4`, `0` panics |
| **Tracked Corpus Batch Suite** | `hwp2x corpus-test fixtures/samples/valid --render-svg` | **11 / 11 unencrypted OK** (`13` total, `2` encrypted skipped, `0` failures/panics in `9.02 ms`) |
| **Crate Packaging** | `cargo package --no-verify` | **PASS** — `635` files, `25.7 MiB` (`5.4 MiB` compressed; `fixtures/`, `scripts/`, `examples/` excluded) |

---

## 2. Tracked Sample Corpus Composition (`fixtures/samples/`)

All 20 tracked fixtures are deterministic, self-authored `Apache-2.0` artifacts reproducible byte-for-byte via `cargo run --example gen_tracked_fixtures` and verified by `fixtures/samples/MANIFEST.sha256.tsv` (**167,090 bytes** / ~`163.2 KiB` total, well under the `1 MiB` ceiling):

- **`fixtures/samples/valid/` (14 files):** `sample_demo.{hwp,hwpx,hml}`, `multipage_report.{hwp,hwpx}` (5 pages), `typography_math.{hwp,hwpx,hml}`, `legacy_johab.hwp` (HWP 3.x), `encrypted_hwp5.hwp` (`EncryptVersion=4` AES-256-CBC), `encrypted_hwpx.hwpx` (ODF 1.2 PBKDF2-SHA256 AES-128-CBC), `distribution_viewtext.hwp`, `ruled_table_doc.pdf`, and `chart_shape.hwpx`.
- **`fixtures/samples/malformed/` (6 files):** `truncated_cfb.hwp`, `corrupt_zip.hwpx`, `xxe_doctype.hml`, `deflate_bomb_tiny.hwpx`, `truncated_hwp3.hwp`, and `corrupt_xref.pdf`.

---

## 3. Visual Pixel-Diff Results (`bash scripts/visual_diff_corpus.sh` @ 96 DPI)

Executed in `--release` mode with a hard pass gate of **`<= 2.0%` pixel mismatch** via `hwp2x render-diff` (exact RGBA pixel mismatch %, MAE on `0..255`, and block-wise 8×8 luminance SSIM). Report written to `target/visual-regression/visual_parity_report.json` (`OVERALL_STATUS=PASS`).

### 3.1 Tracked HWP5 ↔ HWPX Cross-Format Visual Parity (Page 0 @ 96 DPI)

| Fixture Stem | Formats Compared | Mismatch % | 8×8 SSIM | MAE | Gate (`<= 2.0%`) |
| :--- | :--- | ---: | ---: | ---: | :---: |
| `multipage_report` | `.hwp` ↔ `.hwpx` | **`0.364%`** | **0.9996** | 0.143 | **PASS** |
| `typography_math` | `.hwp` ↔ `.hwpx` | **`0.523%`** | **0.9812** | 0.545 | **PASS** |
| `sample_demo` | `.hwp` ↔ `.hwpx` | **`1.112%`** | **0.9650** | 0.933 | **PASS** |

### 3.2 Tracked PDF Round-Trip & PDF Table Reconstruction (Page 0 @ 96 DPI)

| Pipeline / Fixture | Mode | Mismatch % | 8×8 SSIM | MAE | Notes / Gate (`<= 2.0%`) |
| :--- | :--- | ---: | ---: | ---: | :--- |
| `distribution_viewtext.hwp` → PDF → `.hwpx` | `fidelity` | **`0.694%`** | **0.9825** | 0.973 | **PASS** |
| `legacy_johab.hwp` (HWP 3.x) → PDF → `.hwpx` | `fidelity` | **`1.578%`** | **0.9466** | 1.667 | **PASS** |
| `ruled_table_doc.pdf` → `.hwpx` | `editable` & `fidelity` | — | — | — | **PASS** (`pages_rendered = 1`, `detected_tables = 1`) |
| `sample_demo.hwp` → `out1.pdf` vs `out2.pdf` | default `export-pdf` | `0.000%` | `1.0000` | `0.000` | **PASS** (byte-identical `24,140 B`, `cmp -s`) |

### 3.3 Tracked Malformed Fail-Closed Suite (`fixtures/samples/malformed/`)

| Malformed Fixture | Defect Class | Exit Code | Panicked | Gate |
| :--- | :--- | :---: | :---: | :---: |
| `truncated_cfb.hwp` | Truncated HWP 5.0 OLE2/CFB header | `4` | No | **PASS** |
| `corrupt_zip.hwpx` | Corrupted HWPX ZIP central directory | `4` | No | **PASS** |
| `xxe_doctype.hml` | XML `<!DOCTYPE>` / `<!ENTITY>` injection | `4` | No | **PASS** |
| `deflate_bomb_tiny.hwpx` | Deflate bomb exceeding `ParseLimits` | `4` | No | **PASS** |
| `truncated_hwp3.hwp` | Truncated HWP 3.x body stream | `4` | No | **PASS** |
| `corrupt_xref.pdf` | Malformed PDF xref / object stream | `4` | No | **PASS** |

---

## 4. Release-Mode Performance Benchmarks

Measured with `target/release/hwp2x` (`--release` profile) on repository-tracked fixtures:

### 4.1 Tracked Valid Corpus Batch Run (`hwp2x corpus-test fixtures/samples/valid --render-svg`)

| Metric | Verified Value |
| :--- | ---: |
| Total HWP / HWPX / HML / HWP3 files scanned | `13` (`4` HWP5, `4` HWPX, `2` HML, `1` HWP3, `2` encrypted) |
| Unencrypted parsed / paginated / SVG rendered | **11 / 11 / 11** (`2` encrypted cleanly skipped, `0` failures) |
| Total wall-clock elapsed | **`9.02 ms`** |
| Average parse latency | **`2.443 ms`** |

### 4.2 Steady-State Release Micro-Benchmarks (`hwp2x bench fixtures/samples/valid/multipage_report.hwp --iterations 20`)

Tracked 5-page Korean + Latin report (`fixtures/samples/valid/multipage_report.hwp`, `9,728 B`, 20 iterations):

| Stage | Release Timing | Output Size / Speedup | Notes |
| :--- | ---: | ---: | :--- |
| **HWP 5.0 Parse** | **`0.856 ms`** (`855.62 µs`) | `9,728 B` input | Full lossless DocInfo, SecPr & raw-record capture |
| **Cold Pagination & Layout** | **`0.886 ms`** (`885.80 µs`) | 5 pages | OpenType shaping, table/float layout & Paint IR v2 |
| **Cached Layout (`LayoutCache` O(1) hit)** | **`0.31 µs`** | **`2,815.65×`** vs cold | Revision-keyed O(1) `LayoutCache` |
| **Query (Linear Scan, `"2026"`)** | `85.23 µs` | Baseline | Exact match parity (`index build: 638.96 µs`) |
| **Query (Indexed + Cache, `"2026"`)** | **`3.06 µs`** | **`27.89×`** vs linear | `Query Optimizer v4` (Roaring BitSet + RadixTrie) |
| **SVG Export (Page 0)** | **`0.016 ms`** (`15.69 µs`) | `14,813 B` | Deduplicated Paint IR v2 layered SVG |
| **Pure-Rust PNG Export (96 DPI, Page 0)** | **`6.143 ms`** (`6,143.23 µs`) | `300,368 B` | Anti-aliased `tiny-skia` software rasterizer |
| **Deterministic PDF Export (5 pages)** | **`0.566 ms`** (`565.54 µs`) | `400,205 B` | Byte-reproducible PDF output |
