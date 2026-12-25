# `hwp2x` Visual Parity & Release Performance Report

**Project:** **`hwp2x`** (`https://github.com/AquilaXk/hwp2x`, Apache-2.0)  
**Verification Date:** 2026-12-26  
**Methodology:** Fully reproducible, repository-tracked verification against `fixtures/samples/` (**30** `Apache-2.0` fixtures pinned by SHA-256 in `fixtures/samples/MANIFEST.sha256.tsv`: **14** self-authored valid synthetic fixtures, **10** pinned external permissive real-world fixtures from `neolord0/hwplib` and `neolord0/hwpxlib`, and **6** malformed fail-closed adversarial fixtures). Every metric below is reproduced locally and in CI using `python3 scripts/hygiene_audit.py`, `python3 scripts/check_visual_ratchet.py --check --require-pdftoppm`, `python3 scripts/corpus_feature_matrix.py --check`, and `python3 scripts/check_bench_regression.py --check`.

---

## 1. Executive Summary & Verification Gates

| Gate | Command / Artifact | Verified Result |
| :--- | :--- | :--- |
| **Hygiene & Corpus Manifest** | `python3 scripts/hygiene_audit.py` | **PASS** — `0` violations; `#![forbid(unsafe_code)]`; `0` prod `unsafe` / `unwrap()` / `expect()` / `panic!`; **30 / 30** fixtures (`319,252 B`, 20 synthetic + 10 external permissive) verified |
| **Formatting & Static Analysis** | `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`, MSRV `1.88.0` | **PASS** — **0 warnings** (stable, MSRV 1.88.0, `--no-default-features`, `--all-features`, `wasm32`) |
| **Public API Snapshot (Full Recursive Expansion)** | `./scripts/check_public_api.sh` & `./scripts/check_semver.sh` | **PASS** — **2,370** fully expanded public symbols (`reexport=0`, down **-52.9%** from `5,030` pre-tightening) + CHANGELOG-gated SemVer checks (`v0.4.0`) |
| **Tracked HWP5 ↔ HWPX All-Page Parity (96 DPI)** | `python3 scripts/check_visual_ratchet.py --check` (`<= 1.0%`, SSIM `>= 0.98`) | **8 / 8 pages PASS** — exact **`0.000%`** mismatch, **SSIM `1.00000`**, **FG `1.0000`**, **Ink IoU `1.0000`** across all pages of `multipage_report` (5p), `sample_demo` (1p), and `typography_math` (2p) |
| **Independent PDF Rasterizer Cross-Check (96 DPI)** | `hwp2x export-png` vs `hwp2x export-pdf --text-as-paths` → Poppler `pdftoppm` | **22 / 22 pages PASS** across 16 synthetic & external documents — **SSIM `0.97887 – 1.00000`**, external Apache-2.0 fixtures **`0.000% – 2.192%`** mismatch |
| **Independent Headless Office Engine Cross-Check** | ODT/DOCX interop & native HWP 3.x → headless `soffice` → `pdftoppm` | **5 / 5 PASS** — matching page counts (`1/1`), non-empty rendered ink, **SSIM `0.91598 – 0.96817`** |
| **Feature × Sample Coverage Matrix** | `python3 scripts/corpus_feature_matrix.py --check` (`docs/CORPUS_FEATURE_MATRIX.md`) | **PASS** — **15 / 15** feature dimensions pass positive gates across all 30 fixtures |
| **Release Benchmark Ratchet** | `python3 scripts/check_bench_regression.py --check --max-ratio 2.0` (`docs/bench-baseline.json`) | **PASS** — warm-up + median-of-5 across 4 synthetic & external fixtures, `<= 2.0x` ceiling |
| **Deterministic PDF & Fail-Closed Suite** | `export-pdf --text-as-paths` × 2 (`cmp -s`) & `fixtures/samples/malformed/*` | **PASS** — byte-identical (`27,870 B`); **6 / 6** malformed inputs fail closed (`exit 4`, `0` panics) |
| **Fuzz Targets & Coverage Floor** | `fuzz/` (5 seeded libFuzzer targets) & CI `coverage-floor` (`>= 55%` lines) | **ACTIVE** — isolated `fuzz/` crate (`exclude = ["fuzz"]`) + unconditional `cargo-llvm-cov` CI floor |

---

## 2. Tracked Sample Corpus Composition (`fixtures/samples/`)

All 30 tracked fixtures (`319,252 B` total, well under the `1 MiB` ceiling) are strictly `Apache-2.0` licensed and pinned in `fixtures/samples/MANIFEST.sha256.tsv`:

- **Self-Authored Synthetic Valid (`fixtures/samples/valid/`, 14 files):** Reproducible byte-for-byte via `cargo run --example gen_tracked_fixtures` (`sample_demo.{hwp,hwpx,hml}`, `multipage_report.{hwp,hwpx}`, `typography_math.{hwp,hwpx,hml}`, `legacy_johab.hwp`, `encrypted_hwp5.hwp`, `encrypted_hwpx.hwpx`, `distribution_viewtext.hwp`, `ruled_table_doc.pdf`, `chart_shape.hwpx`).
- **External Permissive Real-World (`fixtures/samples/external/`, 10 files):**
  - 5 HWP 5.0 fixtures from `neolord0/hwplib` (`Apache-2.0`, commit `db5269ff723e88626403e3f2b7335ef77213b4f9`): `hwplib_table.hwp`, `hwplib_equation.hwp`, `hwplib_header_footer.hwp`, `hwplib_merging_cell.hwp`, `hwplib_footnote_endnote.hwp`.
  - 5 HWPX fixtures from `neolord0/hwpxlib` (`Apache-2.0`, commit `5c41a49b6af635cc2e9fa36f3b85f737e69ffb2b`): `hwpxlib_simple_table.hwpx`, `hwpxlib_simple_equation.hwpx`, `hwpxlib_header_footer.hwpx`, `hwpxlib_pagesize_margin.hwpx`, `hwpxlib_change_track.hwpx`.
- **Self-Authored Malformed Adversarial (`fixtures/samples/malformed/`, 6 files):** `truncated_cfb.hwp`, `corrupt_zip.hwpx`, `xxe_doctype.hml`, `deflate_bomb_tiny.hwpx`, `truncated_hwp3.hwp`, and `corrupt_xref.pdf`.

---

## 3. Visual Parity Results & Per-Page Quality Ratchet (`docs/visual-baseline.json`)

Executed in `--release` mode at **96 DPI** via `scripts/check_visual_ratchet.py`, enforcing per-document/per-page regression bounds (`mismatch +0.25%`, `SSIM -0.005`, `FG -0.015`, `Ink IoU -0.015`) alongside hard quality floors.

### 3.1 Tracked HWP 5.0 ↔ HWPX Cross-Format Parity (All Pages @ 96 DPI)

| Fixture Stem | Pages | Mismatch % | 8×8 SSIM | FG Accuracy | Ink IoU | MAE | Gate |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | :---: |
| `multipage_report` (p0–p4) | 5 / 5 | **`0.000%`** | **1.00000** | **1.0000** | **1.0000** | 0.000 | **PASS** |
| `sample_demo` (p0) | 1 / 1 | **`0.000%`** | **1.00000** | **1.0000** | **1.0000** | 0.000 | **PASS** |
| `typography_math` (p0–p1) | 2 / 2 | **`0.000%`** | **1.00000** | **1.0000** | **1.0000** | 0.000 | **PASS** |

### 3.2 Independent PDF Rasterizer Cross-Check (`hwp2x` Direct PNG vs Poppler `pdftoppm` @ 96 DPI)

Compares `hwp2x export-png` (`tiny-skia` software rasterizer) against independent Poppler `pdftoppm -png -r 96` rasterization of `hwp2x export-pdf --text-as-paths`:

| Fixture | Origin | Page | Mismatch % | 8×8 SSIM | FG Accuracy | Ink IoU | MAE |
| :--- | :--- | :---: | ---: | ---: | ---: | ---: | ---: |
| `valid/sample_demo.hwp` | Synthetic | p0 | 1.614% | **0.99196** | 0.8927 | 0.8061 | 0.775 |
| `valid/multipage_report.hwp` | Synthetic | p0–p4 | 2.603–8.296% | **0.98707–0.99446** | 0.9121–0.9447 | 0.8384–0.8952 | 1.064–3.058 |
| `valid/typography_math.hwp` | Synthetic | p0–p1 | 0.480–1.724% | **0.99787–0.99919** | 0.9579–0.9710 | 0.9192–0.9437 | 0.148–0.617 |
| `valid/legacy_johab.hwp` | Synthetic | p0 | 1.367% | **0.98637** | 0.8188 | 0.6932 | 0.799 |
| `valid/distribution_viewtext.hwp` | Synthetic | p0 | 0.454% | **0.99782** | 0.8667 | 0.7648 | 0.149 |
| `valid/chart_shape.hwpx` | Synthetic | p0 | 2.358% | **0.98292** | 0.9642 | 0.9309 | 0.966 |
| `external/hwplib_table.hwp` | External (`Apache-2.0`) | p0 | 1.026% | **0.98205** | 0.7227 | 0.5658 | 0.871 |
| `external/hwplib_equation.hwp` | External (`Apache-2.0`) | p0 | 0.090% | **0.99917** | 0.8872 | 0.7973 | 0.029 |
| `external/hwplib_header_footer.hwp` | External (`Apache-2.0`) | p0–p1 | 0.079–1.143% | **0.99539–0.99937** | 0.8739–0.8973 | 0.7761–0.8137 | 0.025–0.355 |
| `external/hwplib_merging_cell.hwp` | External (`Apache-2.0`) | p0 | 2.192% | **0.97887** | 0.8043 | 0.6726 | 1.622 |
| `external/hwplib_footnote_endnote.hwp` | External (`Apache-2.0`) | p0 | 0.101% | **0.99901** | 0.7977 | 0.6635 | 0.063 |
| `external/hwpxlib_simple_table.hwpx` | External (`Apache-2.0`) | p0 | 0.287% | **0.99452** | 0.7663 | 0.6211 | 0.268 |
| `external/hwpxlib_simple_equation.hwpx` | External (`Apache-2.0`) | p0 | 0.100% | **0.99982** | 0.8843 | 0.7925 | 0.037 |
| `external/hwpxlib_header_footer.hwpx` | External (`Apache-2.0`) | p0 | 0.061% | **0.99995** | 0.9278 | 0.8654 | 0.018 |
| `external/hwpxlib_pagesize_margin.hwpx` | External (`Apache-2.0`) | p0 | **`0.000%`** | **1.00000** | **1.0000** | **1.0000** | 0.000 |
| `external/hwpxlib_change_track.hwpx` | External (`Apache-2.0`) | p0 | 0.056% | **0.99944** | 0.8805 | 0.7864 | 0.019 |

> Note: On dense text pages such as `multipage_report.hwp`, sub-pixel anti-aliasing differences between `tiny-skia`'s 4-level linear coverage and Poppler's sRGB gamma coverage account for `2.6%–8.3%` edge pixels at `>4/255` channel delta while geometry and ink overlap stay near 1:1 (`SSIM 0.987–0.994`, `FG 0.91–0.94`, `MAE 1.1–3.1`).

### 3.3 Independent Headless Office Engine Cross-Check (`soffice` → `pdftoppm` @ 96 DPI)

| Case | Mode | Pages (`hwp2x`/`soffice`) | 8×8 SSIM | Ink Pixels (`hwp2x`/`soffice`) | Gate |
| :--- | :--- | :---: | ---: | ---: | :---: |
| `valid/legacy_johab.hwp` | Native HWP 3.x import | 1 / 1 | **0.94570** | 12,157 / 52,306 | **PASS** |
| `valid/sample_demo.hwp` | ODT interop export | 1 / 1 | **0.91598** | 15,404 / 5,277 | **PASS** |
| `valid/sample_demo.hwp` | DOCX interop export | 1 / 1 | **0.91666** | 15,404 / 4,814 | **PASS** |
| `external/hwplib_table.hwp` | ODT interop export | 1 / 1 | **0.93446** | 9,189 / 6,353 | **PASS** |
| `external/hwpxlib_simple_table.hwpx` | ODT interop export | 1 / 1 | **0.96817** | 2,303 / 3,110 | **PASS** |

---

## 4. Release Benchmark Baseline & Ratchet (`docs/bench-baseline.json`)

Measured with `python3 scripts/check_bench_regression.py` (`--release`, 1 warm-up + median of 5 runs × 10 iterations per fixture, enforced in CI at `<= 2.0x`):

| Fixture | Parse | Layout (Cold) | SVG (p0) | PNG 96 DPI (p0) | PDF (Full) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `valid/multipage_report.hwp` (5p) | `1,177.0 µs` | `781.0 µs` | `15.0 µs` | `4,037.0 µs` | `583.0 µs` |
| `valid/sample_demo.hwpx` (1p) | `803.5 µs` | `74.0 µs` | `7.0 µs` | `1,530.0 µs` | `38.0 µs` |
| `external/hwplib_table.hwp` (1p) | `662.4 µs` | `42.0 µs` | `4.0 µs` | `1,104.0 µs` | `5.0 µs` |
| `external/hwpxlib_simple_table.hwpx` (1p) | `603.8 µs` | `22.0 µs` | `2.0 µs` | `991.0 µs` | `3.0 µs` |
