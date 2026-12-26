# `hwp2x` Worst-Case Visual Quality Queue

This tracked queue ranks the lowest-scoring real-world external and synthetic fixtures from `docs/visual-baseline.json` (96 DPI, evaluated via `scripts/check_visual_ratchet.py`) so layout, rasterizer, PDF import, and office-interop fixes stay prioritized by measured impact rather than guesswork.

Every item below is reproducible with:
```bash
python3 scripts/check_visual_ratchet.py --check --require-pdftoppm --require-soffice
```

---

## 1. Resolved in Round 3 (Moved Out of Worst-Case Queue)

| Fixture / Suite | Previous Score | Round 3 Score (macOS 96 DPI) | Root Cause & Fix |
| :--- | :--- | :--- | :--- |
| `external/hwplib_distribution.hwp` (ViewText) | **Parse FAIL** (`corrupt deflate stream`) | **PASS** (`2/2` pages, SSIM `0.99160`, FG `0.9407`, IoU `0.8880`) | `src/parser/hwp5/crypto.rs` started MSVC LCG unmasking at byte 4 instead of byte 0; aligned to HWP 5.0 spec (`i = 0..256`, XOR `i >= 4`). |
| `external/hwplib_table.hwp` (Poppler) | MM `1.03%`, SSIM `0.98205`, FG `0.7227`, IoU `0.5658` | **MM `0.15%`, SSIM `0.99981`, FG `0.9883`, IoU `0.9768`** | `src/renderer/png.rs` rasterized `0.45px` hairlines as 2-row blurred gray bands; snapped axis-aligned hairlines to crisp 1px pixel centers (PDF §6.5.2). |
| `external/hwplib_merging_cell.hwp` (Poppler) | MM `2.19%`, SSIM `0.97887`, FG `0.8043`, IoU `0.6726` | **MM `0.54%`, SSIM `0.99601`, FG `0.9502`, IoU `0.9052`** | Same axis-aligned hairline snapping + macOS `SystemFontCatalog` (`src/renderer/font_env.rs`). |
| `external/hwpxlib_simple_table.hwpx` (Poppler) | MM `0.29%`, SSIM `0.99452`, FG `0.7663`, IoU `0.6211` | **MM `0.02%`, SSIM `0.99997`, FG `0.9964`, IoU `0.9929`** | Same axis-aligned hairline snapping. |
| `external/hwpxlib_simple_rectangle.hwpx` & `simple_line.hwpx` (Poppler) | FG `0.6858` / `0.6656`, IoU `0.5218` / `0.4989` | **FG `0.9959` / `0.9977`, IoU `0.9918` / `0.9954`** | Added rectilinear `PaintOp::StrokePath` hairline snapping in `src/renderer/png.rs`. |
| `external/hwpxlib_simple_table.hwpx::odt` (`soffice`) | SSIM `0.96817`, FG `0.0284`, IoU `0.0144` | **SSIM `0.98398`, FG `0.1776`, IoU `0.0974`** (`DOCX`: SSIM `0.98550`, FG `0.2919`) | Fixed ODT/DOCX top/bottom margins to include HWP `header_margin`/`footer_margin` and switched ODT tables from `table:align="margins"` to `table:align="left"` (`src/interop/odt.rs`, `src/interop/docx.rs`). |
| External corpus float panic (`tracked_corpus_suite`) | Panic in `resolve_float_rect` (`min > max` by 1 ULP) | **PASS** (all 54 external fixtures, 0 panics) | Guarded IEEE-754 rounding in `src/renderer/float_placement/anchor.rs` with `.max(clamp_h.x)`. |
| Ubuntu CI Full Calibration (`platforms.linux`) | 16/60 Poppler + 5/30 `soffice` calibrated; 44/25 provisional | **106 / 106 calibrated (`calibrated_on_platform: true`)** | Locked all 60 Poppler docs (76 pages) and 30 `soffice` cases from Ubuntu CI run `51872267519` (e.g., Linux `hwplib_table.hwp` FG `0.7211 -> 0.9833`, `hwplib_merging_cell.hwp` FG `0.7664 -> 0.9498`, `hwpxlib_simple_table.hwpx` FG `0.7651 -> 0.9961`) and enabled the `soffice` math module + `fonts-opensymbol` in `regression.yml`. |

---

## 2. Active Worst-Case Queue — Independent Poppler Cross-Check (`pdf_rasterizer_cross_check`)

Ranked by lowest Foreground F1 (`FG`) and SSIM across all **60 documents / 76 pages**:

| Priority | Fixture & Page | SSIM | FG | Ink IoU | Mismatch % | Root Cause | Next Engineering Action |
| :---: | :--- | ---: | ---: | ---: | ---: | :--- | :--- |
| **P1** | `external/hwplib_grouped_shapes.hwp` (p0) | `0.99898` | `0.7442` | `0.5927` | `0.023%` | Non-axis-aligned / thin diagonal strokes inside grouped shapes differ in sub-pixel AA between `tiny-skia` and Poppler. | Normalize sub-1px diagonal stroke floor (`>= 0.75px`) consistently across PNG and PDF backends (`src/renderer/png.rs`, `src/renderer/pdf.rs`). |
| **P1** | `external/hwpxlib_simple_connectline.hwpx` (p0) | `0.99831` | `0.7789` | `0.6379` | `0.075%` | Curved/angled connector lines and arrowheads use hairline strokes without end-cap snapping. | Align connector stroke cap/width and arrowhead geometry between `png.rs` and `pdf.rs`. |
| **P1** | `external/hwpxlib_simple_curve.hwpx` (p0) | `0.99780` | `0.7814` | `0.6412` | `0.050%` | Cubic Bezier curves with `<= 0.5px` stroke width have higher linear-vs-sRGB AA edge variance. | Apply consistent minimum visible stroke width (`0.75px`) for curved shape strokes. |
| **P1** | `external/hwpxlib_project_plan.hwpx` (p0) | `0.96922` | `0.8085` | `0.6786` | `1.652%` | Complex multi-table Korean project plan with colored fills and dense nested cell borders. | Audit nested cell background fill vs border z-order and stroke width in `src/renderer/layout.rs`. |
| **P2** | `external/hwpxlib_sample1.hwpx` (p0) | `0.99795` | `0.8052` | `0.6740` | `0.141%` | Thin curved outline paths on mixed drawing elements. | Covered by P1 curved-stroke alignment. |
| **P2** | `external/hwplib_arc_curve.hwp` (p1) | `0.99548` | `0.8387` | `0.7223` | `0.085%` | Arc/curve stroke coverage variance on thin outlines. | Covered by P1 curved-stroke alignment. |
| **P2** | `external/hwplib_clickhere_field.hwp` (p1) | `0.97401` | `0.9409` | `0.8883` | `20.346%` | Wall-to-wall dense Korean text page (~25% ink area); `tiny-skia` linear vs Poppler sRGB gamma AA shifts edge pixels `> 4/255` even though `FG = 0.9409`. | Investigate sRGB gamma-corrected glyph coverage blending in `src/renderer/png.rs` to cut AA edge mismatch on dense pages (`multipage_report`, `hwplib_distribution`, `hwplib_clickhere_field`). |

---

## 3. Active Worst-Case Queue — Independent Headless `soffice` Cross-Check (`office_engine_cross_check`)

Ranked by page-count discrepancy, SSIM, and foreground overlap across all **30 cases**:

| Priority | Case | Pages (`hwp2x`/`soffice`) | `pdftotext` Recall | SSIM | FG | Root Cause | Next Engineering Action |
| :---: | :--- | :---: | ---: | ---: | ---: | :--- | :--- |
| **P1** | `valid/multipage_report.hwp::odt` & `::docx` | `5/5` | `1.000` | `0.6966` / `0.7167` | `0.110` / `0.132` | Cross-engine font metric / line-height drift accumulates over dense multi-page tables and paragraphs. | Emit explicit `fo:line-height` and font-family fallback stack (`Noto Sans CJK KR` / `AppleSDGothicNeo`) in `src/interop/odt.rs` and `src/interop/docx.rs`. |
| **P1** | `external/hwplib_distribution.hwp::odt` | `2/3` | `0.998` | `0.7548` | `0.023` | Dense 64-paragraph public bid notice overflows onto page 3 in `soffice` due to slight line-height / paragraph-spacing inflation. | Map HWP percentage line-spacing (`160%`) to exact ODF proportional line-height matching HWP font-leading semantics (`~1.28x` vs CSS `1.60x`). |
| **P1** | `external/hwpxlib_project_plan.hwpx::odt` | `2/3` | `1.000` | `0.7905` | `0.048` | Table row heights and cell margins are not emitted as `style:min-row-height` in ODT. | Emit explicit `style:min-row-height` and per-cell `fo:padding-{left,right,top,bottom}` in `src/interop/odt.rs`. |
| **P2** | `external/hwplib_footnote_endnote.hwp::odt`, `hwplib_para_head.hwp::odt`, `hwpxlib_multi_column.hwpx::odt` | `1/2`, `3/4`, `3/4` | `1.000` | `0.949–0.995` | `0.017–0.216` | Endnote page break, multi-column section properties (`style:columns`), and heading spacing differ by 1 page in `soffice`. | Emit ODF `<style:columns>` on multi-column sections in `src/interop/odt.rs`. |
| **P2** | `valid/legacy_johab.hwp::native_hwp3` | `1/1` | `0.654` | `0.9495` | `0.178` | External `soffice` HWP 3.x filter omits several KSSM Johab/table glyphs; `hwp2x` extracts 100% of the Johab text. | Track as known external-oracle limitation (no `hwp2x` defect). |

---

## 4. Active Worst-Case Queue — PDF Round-Trip & Media Coverage

| Priority | Item | Current Metric | Root Cause | Next Engineering Action |
| :---: | :--- | :--- | :--- | :--- |
| **P1** | `pdf_roundtrip`: `legacy_johab.hwp` & `distribution_viewtext.hwp` | Mismatch `1.344%` / `0.448%`, SSIM `0.941` / `0.985`, FG `0.135` / `0.481` (up from `0.006` / `0.000`) | Round 3 compensated `TextBox` padding (`src/pdf_import/reconstruct.rs`), lifting `distribution_viewtext` FG `0.000 -> 0.481` and `legacy_johab` FG `0.006 -> 0.135`. Remaining gap: CLI `export-pdf` (without `--text-as-paths`) uses v1 Type1 Helvetica + vector curves for CJK without a `/ToUnicode` CMap. | Wire `export-pdf` default mode to v2 `render_paint_document_to_pdf` (`PdfTextMode::EmbeddedSubset` with TrueType `CIDFontType2` + `/ToUnicode` CMap) once cross-platform CMap round-trip tests pass. |
| **P2** | `external/hwpxlib_simple_picture.hwpx` (JPEG BinData) | Parses & round-trips cleanly; renders `0` ink on JPEG payload | `hwp2x` has zero C deps and pure-Rust PNG decoding (`png` crate); pure-Rust JPEG decoding is not yet wired for embedded `BinData/*.jpg`. | Evaluate permissive pure-Rust JPEG decoder (e.g., `zune-jpeg`, MIT/Apache-2.0, zero unsafe) for embedded JPEG rasterization. |
