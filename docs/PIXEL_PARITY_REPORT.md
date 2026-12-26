# `hwp2x` Visual Parity & Release Performance Report

**Project:** **`hwp2x`** (`https://github.com/AquilaXk/hwp2x`, Apache-2.0)  
**Verification Date:** 2026-12-26  
**Methodology:** Fully reproducible, repository-tracked verification against `fixtures/samples/` (**74** `Apache-2.0` fixtures, **`1,417,516 B` (`1.35 MiB`)** total, pinned by SHA-256 in `fixtures/samples/MANIFEST.sha256.tsv`: **54** pinned external permissive real-world fixtures from `neolord0/hwplib` [25 HWP 5.0] and `neolord0/hwpxlib` [29 HWPX], **14** self-authored deterministic synthetic valid fixtures, and **6** malformed fail-closed adversarial fixtures). Every metric below is reproduced locally and in CI using `python3 scripts/hygiene_audit.py`, `python3 scripts/check_visual_ratchet.py --check --require-pdftoppm --require-soffice`, `python3 scripts/corpus_feature_matrix.py --check`, and `python3 scripts/check_bench_regression.py --check`.

> **External Reference Oracle Boundary (Honest Scope Disclosure):**  
> Automated CI and local verification use open, reproducible external reference engines: **Poppler (`pdftoppm` / `pdftotext`)** for independent PDF cross-rasterization and text extraction, and a **headless office suite (`soffice`)** for native HWP 3.x import, ODT/DOCX interop layout verification, and post-edit document reopen. **Proprietary desktop viewers are not part of the automated CI oracle**; cross-engine differences in font substitution, line-leading conventions, and proprietary viewer heuristics are tracked explicitly in [`docs/QUALITY_QUEUE.md`](QUALITY_QUEUE.md).

---

## 1. Executive Summary & Dual-Platform Verification Gates (Linux CI vs macOS Local)

| Gate | Linux CI Enforced (`ubuntu-latest`, `fonts-noto-cjk`) | macOS Local (`aarch64`, `AppleMyungjo` / `AppleSDGothicNeo`) |
| :--- | :--- | :--- |
| **Hygiene & Corpus Manifest** | **PASS** — `0` violations, `#![forbid(unsafe_code)]`, `0` prod `unwrap()`/`expect()`/`panic!`, **74 / 74** SHA-256 verified (**54** external + **20** synthetic, `1.35 MiB`) | **PASS** — identical **74 / 74** manifest & static safety audit |
| **Static Analysis & MSRV `1.88.0`** | **PASS** — `0` warnings (stable, MSRV `1.88.0`, `--no-default-features`, `--all-features`, `wasm32`) | **PASS** — `0` warnings across all feature & target combinations |
| **Public API & Non-Bypass SemVer** | **PASS** — **2,370** expanded symbols (`reexport=0`), non-bypass `scripts/check_semver.sh` (rejects same-commit / in-place same-version advances; requires `### Breaking Changes` on breaking bumps) | **PASS** — identical `v0.4.0` SemVer compatibility |
| **Independent Oracle Share** | **91.4%** external oracle (`106 / 116` checks: **60 docs / 76 pages** Poppler + **30** headless `soffice` cases vs `10` self-comparison checks) | **91.4%** external oracle (`106 / 116` checks) |
| **Poppler `pdftoppm` Cross-Check (96 DPI)** | **60 docs / 76 pages PASS** (Ubuntu CI calibrated: SSIM **`0.95930–1.00000`**, external tables **SSIM `0.9963–1.0000` / FG `0.950–0.996` / IoU `0.904–0.992`**) | **60 docs / 76 pages PASS** — SSIM **`0.96922–1.00000`**, external tables **SSIM `0.9960–1.0000` / FG `0.950–0.996` / IoU `0.905–0.993`** |
| **Headless `soffice` + `pdftotext` Cross-Check** | **30 / 30 cases** calibrated on Ubuntu CI (SSIM **`0.6218–0.9953`**, `22 / 30` exact pages, **4 / 4 post-edit `edit_ok=True`**, `soffice` math module wired for DOCX `<m:oMath>`) | **30 / 30 PASS** — SSIM **`0.6966–0.9953`**, `pdftotext` recall **`0.963–1.000`** across all 29 ODT/DOCX cases, **4 / 4 post-edit `edit_ok=True`** |
| **Tracked HWP5 ↔ HWPX Pairs (96 DPI)** | **8 / 8 pages PASS** — exact **`0.000%`** mismatch, **SSIM `1.00000`**, **FG `1.0000`**, **Ink IoU `1.0000`** | **8 / 8 pages PASS** — exact **`0.000%`** mismatch, **SSIM `1.00000`** |
| **Feature × Sample Matrix** | **PASS** — **15 / 15** tightened positive gates across all **74** fixtures (`docs/CORPUS_FEATURE_MATRIX.md`) | **PASS** — **15 / 15** gates PASS |
| **Monotonic Baseline & Quality Queue** | Enforced via `scripts/check_visual_ratchet.py --update-baseline` (refuses silent lowering/dropping without `--allow-regression --reason`) + [`docs/QUALITY_QUEUE.md`](QUALITY_QUEUE.md) | Enforced identically |
| **Deterministic PDF & Fail-Closed** | **PASS** — byte-identical (`cmp -s`); **6 / 6** malformed inputs fail closed (`exit 4`, `0` panics) | **PASS** — byte-identical; **6 / 6** fail closed |

---

## 2. Tracked Sample Corpus Composition (`fixtures/samples/`)

All **74** tracked fixtures (`1,417,516 B` = `1.35 MiB`, well under the `4 MiB` ceiling) are strictly `Apache-2.0` licensed and SHA-256 pinned in `fixtures/samples/MANIFEST.sha256.tsv`:

- **External Permissive Real-World (`fixtures/samples/external/`, 54 files — 73% of tracked corpus):**
  - **25 HWP 5.0 fixtures** from `neolord0/hwplib` (`Apache-2.0`, commit `db5269ff723e88626403e3f2b7335ef77213b4f9`): tables, merged cells, equations, headers/footers, footnotes/endnotes, real-world `ViewText` distribution (`hwplib_distribution.hwp`), embedded pictures, textboxes, charts, fields, click-here fields, numbering 1–10 levels, paragraph heads, master pages, captions, bookmarks, dutmal/ruby, compose characters, hidden comments, page hiding, new numbering, polygons, arcs/curves, lines/rectangles/ellipses, and grouped shapes.
  - **29 HWPX fixtures** from `neolord0/hwpxlib` (`Apache-2.0`, commit `5c41a49b6af635cc2e9fa36f3b85f737e69ffb2b`): simple/nested/highlighted tables, multi-page project plan (`hwpxlib_project_plan.hwpx`), dense multi-paragraph (`hwpxlib_multipara.hwpx`), multi-column (`hwpxlib_multi_column.hwpx`), equations, headers/footers, page size/margins, page functions, change tracking, numbering/para-head, nested rectangles, containers, pictures, TextArt, dutmal, compose characters, form buttons/combobox/edit controls, lines, connectors, rectangles, ellipses, polygons, arcs, and curves.
- **Self-Authored Synthetic Valid (`fixtures/samples/valid/`, 14 files):** Reproducible byte-for-byte via `cargo run --example gen_tracked_fixtures` (`sample_demo.{hwp,hwpx,hml}`, `multipage_report.{hwp,hwpx}`, `typography_math.{hwp,hwpx,hml}`, `legacy_johab.hwp`, `encrypted_hwp5.hwp`, `encrypted_hwpx.hwpx`, `distribution_viewtext.hwp`, `ruled_table_doc.pdf`, `chart_shape.hwpx`).
- **Self-Authored Malformed Adversarial (`fixtures/samples/malformed/`, 6 files):** `truncated_cfb.hwp`, `corrupt_zip.hwpx`, `xxe_doctype.hml`, `deflate_bomb_tiny.hwpx`, `truncated_hwp3.hwp`, and `corrupt_xref.pdf`.

---

## 3. Dual-Platform Visual Parity Results (`docs/visual-baseline.json`, 96 DPI)

Executed in `--release` mode at **96 DPI** via `scripts/check_visual_ratchet.py`, enforcing strict per-page regression bounds (`mismatch +0.25%`, `SSIM -0.005`, `FG -0.015`, `Ink IoU -0.015`) on platform-calibrated entries and hard quality floors across both Linux CI and macOS local profiles.

### 3.1 Independent Poppler `pdftoppm` Cross-Check — Selected Key Fixtures (Linux CI vs macOS Local)

Full 60-document / 76-page per-page data is stored in `docs/visual-baseline.json` (100% calibrated on both Ubuntu CI and macOS). Table below leads with Ubuntu CI Round 3 calibrated measurements alongside macOS measurements:

| Fixture | Origin | Page | Linux CI R3 (MM% / SSIM / FG / IoU) | macOS Local R3 (MM% / SSIM / FG / IoU) |
| :--- | :--- | :---: | :--- | :--- |
| `external/hwplib_table.hwp` | External (`Apache-2.0`) | p0 | **`0.15%` / `0.99981` / `0.9833` / `0.9672`** | **`0.15%` / `0.99981` / `0.9883` / `0.9768`** |
| `external/hwplib_merging_cell.hwp` | External (`Apache-2.0`) | p0 | **`0.56%` / `0.99629` / `0.9498` / `0.9044`** | **`0.54%` / `0.99601` / `0.9502` / `0.9052`** |
| `external/hwpxlib_simple_table.hwpx` | External (`Apache-2.0`) | p0 | **`0.02%` / `0.99997` / `0.9961` / `0.9921`** | **`0.02%` / `0.99997` / `0.9964` / `0.9929`** |
| `external/hwplib_footnote_endnote.hwp` | External (`Apache-2.0`) | p0 | **`0.04%` / `0.99990` / `0.9484` / `0.9019`** | **`0.04%` / `0.99989` / `0.9479` / `0.9009`** |
| `external/hwplib_header_footer.hwp` | External (`Apache-2.0`) | p0–p1 | **`0.07–0.85%` / `0.9974–0.9997` / `0.943–0.946`** | **`0.07–0.83%` / `0.9992–0.9999` / `0.950–0.964`** |
| `external/hwplib_equation.hwp` | External (`Apache-2.0`) | p0 | **`0.06%` / `0.99977` / `0.9229` / `0.8569`** | **`0.05%` / `0.99983` / `0.9482` / `0.9016`** |
| `external/hwplib_distribution.hwp` | External (`ViewText`) | p0–p1 | **`7.11–7.43%` / `0.9889–0.9899` / `0.927–0.943`** | **`6.92–7.27%` / `0.9902–0.9916` / `0.941` / `0.888`** |
| `external/hwpxlib_nested_table.hwpx` | External (`Apache-2.0`) | p0 | **`0.42%` / `0.99905` / `0.9918` / `0.9837`** | **`0.41%` / `0.99905` / `0.9941` / `0.9882`** |
| `external/hwpxlib_simple_rectangle.hwpx` | External (`Apache-2.0`) | p0 | **`0.02%` / `0.99998` / `0.9913` / `0.9827`** | **`0.02%` / `0.99998` / `0.9959` / `0.9918`** |
| `external/hwpxlib_project_plan.hwpx` | External (`Apache-2.0`) | p0–p1 | **`0.01–1.68%` / `0.9677–1.0000` / `0.807–0.942`** | **`0.01–1.65%` / `0.9692–1.0000` / `0.809–0.937`** |
| `valid/sample_demo.hwp` | Synthetic | p0 | **`1.26%` / `0.99781` / `0.9464` / `0.8983`** | **`1.21%` / `0.99806` / `0.9481` / `0.9013`** |
| `valid/multipage_report.hwp` | Synthetic | p0–p4 | **`2.10–7.00%` / `0.9910–0.9973` / `0.942–0.950`** | **`0.58–7.83%` / `0.9902–0.9995` / `0.942–0.960`** |
| `valid/typography_math.hwp` | Synthetic | p0–p1 | **`0.44–1.59%` / `0.9980–0.9994` / `0.952` / `0.908`** | **`0.44–1.55%` / `0.9978–0.9995` / `0.947–0.961`** |
| `valid/legacy_johab.hwp` | Synthetic (`HWP 3.x`) | p0 | **`0.75%` / `0.99905` / `0.9598` / `0.9227`** | **`0.74%` / `0.99923` / `0.9644` / `0.9312`** |

### 3.2 Independent Headless `soffice` + `pdftotext` Cross-Check (30 Cases, Including Post-Edit Reopen)

All **30** independent headless `soffice` cases (1 native HWP 3.x + 25 ODT/DOCX interop exports + **4 post-edit `hwp2x redact` ODT/DOCX reopens**) verify rendered ink, page counts, pixel SSIM/FG/IoU, and independent `pdftotext` text recall:

| Category | Cases | Linux CI R3 (Pages / SSIM) | macOS R3 (Pages / SSIM / `pdftotext`) | Notes |
| :--- | :---: | :---: | :---: | :--- |
| **Native HWP 3.x Import** (`legacy_johab.hwp`) | 1 | `1 / 1` / `0.9493` (`txt 0.654`) | `1 / 1` / `0.9495` (`txt 0.654`) | Direct HWP 3.x parse by external `soffice` filter |
| **Synthetic ODT & DOCX Interop** (`sample_demo`, `multipage_report`, `typography_math`, `distribution_viewtext`) | 7 | `5 / 7` exact / `0.6218 – 0.9816` | `7 / 7` exact / `0.6966 – 0.9874` (`0.963–1.000`) | Linux `regression.yml` installs the `soffice` math module + `fonts-opensymbol` for DOCX `<m:oMath>` |
| **External Apache-2.0 ODT & DOCX Interop** (18 real `hwplib` / `hwpxlib` fixtures) | 18 | `12 / 18` exact / `0.6539 – 0.9953` (`txt 1.000` all 18) | `13 / 18` exact / `0.7548 – 0.9953` (`0.998–1.000`) | Includes real `ViewText` `hwplib_distribution.hwp`, merged/nested/highlighted tables, multi-column, footnotes |
| **Post-Edit Reopen (`hwp2x redact` → ODT/DOCX → `soffice`)** | 4 | **`4 / 4` exact (`1/1`)** / `0.8945 – 0.9835` (`4/4 edit_ok`) | **`4 / 4` exact (`1/1`)** / `0.9195 – 0.9837` (`0.964–1.000`, `4/4 edit_ok`) | Redacted replacement token verified in `soffice` `pdftotext` output |

### 3.3 Tracked HWP 5.0 ↔ HWPX Cross-Format Parity (Self-Comparison, All Pages @ 96 DPI)

| Fixture Stem | Pages | Mismatch % | 8×8 SSIM | FG Accuracy | Ink IoU | MAE | Gate |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | :---: |
| `multipage_report` (p0–p4) | 5 / 5 | **`0.000%`** | **1.00000** | **1.0000** | **1.0000** | 0.000 | **PASS** |
| `sample_demo` (p0) | 1 / 1 | **`0.000%`** | **1.00000** | **1.0000** | **1.0000** | 0.000 | **PASS** |
| `typography_math` (p0–p1) | 2 / 2 | **`0.000%`** | **1.00000** | **1.0000** | **1.0000** | 0.000 | **PASS** |

---

## 4. Release Benchmark Baseline & Ratchet (`docs/bench-baseline.json`)

Measured with `python3 scripts/check_bench_regression.py` (`--release`, 1 warm-up + median of 5 runs × 10 iterations per fixture, enforced in CI at `<= 2.0x`):

| Fixture | Platform | Parse | Layout (Cold) | SVG (p0) | PNG 96 DPI (p0) | PDF (Full) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| `valid/multipage_report.hwp` (5p) | Linux CI (`x86_64`) | `1,190.5 µs` | `1,028.0 µs` | `17.0 µs` | `10,308.0 µs` | `2,427.0 µs` |
| `valid/multipage_report.hwp` (5p) | macOS (`aarch64`) | `834.4 µs` | `880.0 µs` | `16.0 µs` | `9,345.0 µs` | `2,755.0 µs` |
| `valid/sample_demo.hwpx` (1p) | Linux CI (`x86_64`) | `569.8 µs` | `164.0 µs` | `10.0 µs` | `4,125.0 µs` | `91.0 µs` |
| `valid/sample_demo.hwpx` (1p) | macOS (`aarch64`) | `513.3 µs` | `60.0 µs` | `10.0 µs` | `2,586.0 µs` | `116.0 µs` |
| `external/hwplib_table.hwp` (1p) | Linux CI (`x86_64`) | `357.0 µs` | `90.0 µs` | `7.0 µs` | `3,800.0 µs` | `27.0 µs` |
| `external/hwplib_table.hwp` (1p) | macOS (`aarch64`) | `303.2 µs` | `33.0 µs` | `6.0 µs` | `1,251.0 µs` | `5.0 µs` |
| `external/hwpxlib_simple_table.hwpx` (1p) | Linux CI (`x86_64`) | `772.9 µs` | `70.0 µs` | `4.0 µs` | `3,110.0 µs` | `5.0 µs` |
| `external/hwpxlib_simple_table.hwpx` (1p) | macOS (`aarch64`) | `656.2 µs` | `17.0 µs` | `4.0 µs` | `982.0 µs` | `4.0 µs` |
