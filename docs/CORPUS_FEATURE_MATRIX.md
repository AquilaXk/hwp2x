# `hwp2x` Corpus Feature × Sample Coverage Matrix

Generated deterministically by `scripts/corpus_feature_matrix.py` from `fixtures/samples/MANIFEST.sha256.tsv` using the live `hwp2x` CLI (`info`, `dump`, `to-markdown`, `export-svg`, `import-pdf`). Do not edit manually.

## Feature Coverage Gate Summary

| Feature Dimension | Covered Samples | Minimum Gate | Status |
| :--- | ---: | ---: | :---: |
| HWP 5.0 (`hwp5`) | 10 | >= 8 | **PASS** |
| HWP 3.x (`hwp3`) | 1 | >= 1 | **PASS** |
| HWPX (`hwpx`) | 10 | >= 9 | **PASS** |
| HML (`hml`) | 2 | >= 2 | **PASS** |
| PDF (`pdf`) | 1 | >= 1 | **PASS** |
| External (`external`) | 10 | >= 10 | **PASS** |
| CJK (`cjk`) | 12 | >= 12 | **PASS** |
| Tables (`tables`) | 11 | >= 6 | **PASS** |
| Equations (`equations`) | 8 | >= 4 | **PASS** |
| Hdr/Ftr (`headers_footers`) | 7 | >= 5 | **PASS** |
| Multi-Pg (`multipage`) | 6 | >= 1 | **PASS** |
| Shapes/Charts (`shapes_charts`) | 1 | >= 1 | **PASS** |
| Encrypted (`encrypted`) | 2 | >= 2 | **PASS** |
| ViewText (`viewtext`) | 1 | >= 1 | **PASS** |
| Fail-Closed (`fail_closed`) | 6 | >= 6 | **PASS** |

Total tracked fixtures: **30** (External permissive: **10**, Synthetic valid: **14**, Malformed fail-closed: **6**).

## Per-Sample Feature Matrix

| Fixture | Origin | Pages | HWP 5.0 | HWP 3.x | HWPX | HML | PDF | External | CJK | Tables | Equations | Hdr/Ftr | Multi-Pg | Shapes/Charts | Encrypted | ViewText | Fail-Closed |
| :--- | :--- | ---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `external/hwplib_equation.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | Y | · | · | · | · | · | · |
| `external/hwplib_footnote_endnote.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwplib_header_footer.hwp` | External | 2 | Y | · | · | · | · | Y | · | · | · | Y | Y | · | · | · | · |
| `external/hwplib_merging_cell.hwp` | External | 1 | Y | · | · | · | · | Y | · | Y | · | · | · | · | · | · | · |
| `external/hwplib_table.hwp` | External | 1 | Y | · | · | · | · | Y | · | Y | · | · | · | · | · | · | · |
| `external/hwpxlib_change_track.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwpxlib_header_footer.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | Y | · | · | · | · | · |
| `external/hwpxlib_pagesize_margin.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_equation.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | Y | · | · | · | · | · | · |
| `external/hwpxlib_simple_table.hwpx` | External | 1 | · | · | Y | · | · | Y | · | Y | · | · | · | · | · | · | · |
| `malformed/corrupt_xref.pdf` | Synthetic (adversarial) | 0 | · | · | · | · | · | · | · | · | · | · | · | · | · | · | Y |
| `malformed/corrupt_zip.hwpx` | Synthetic (adversarial) | 0 | · | · | · | · | · | · | · | · | · | · | · | · | · | · | Y |
| `malformed/deflate_bomb_tiny.hwpx` | Synthetic (adversarial) | 0 | · | · | · | · | · | · | · | · | · | · | · | · | · | · | Y |
| `malformed/truncated_cfb.hwp` | Synthetic (adversarial) | 0 | · | · | · | · | · | · | · | · | · | · | · | · | · | · | Y |
| `malformed/truncated_hwp3.hwp` | Synthetic (adversarial) | 0 | · | · | · | · | · | · | · | · | · | · | · | · | · | · | Y |
| `malformed/xxe_doctype.hml` | Synthetic (adversarial) | 0 | · | · | · | · | · | · | · | · | · | · | · | · | · | · | Y |
| `valid/chart_shape.hwpx` | Synthetic | 1 | · | · | Y | · | · | · | Y | Y | · | · | · | Y | · | · | · |
| `valid/distribution_viewtext.hwp` | Synthetic | 1 | Y | · | · | · | · | · | Y | · | · | · | · | · | · | Y | · |
| `valid/encrypted_hwp5.hwp` | Synthetic | 0 | Y | · | · | · | · | · | · | · | · | · | · | · | Y | · | · |
| `valid/encrypted_hwpx.hwpx` | Synthetic | 0 | · | · | Y | · | · | · | · | · | · | · | · | · | Y | · | · |
| `valid/legacy_johab.hwp` | Synthetic | 1 | · | Y | · | · | · | · | Y | Y | · | · | · | · | · | · | · |
| `valid/multipage_report.hwp` | Synthetic | 5 | Y | · | · | · | · | · | Y | Y | · | Y | Y | · | · | · | · |
| `valid/multipage_report.hwpx` | Synthetic | 5 | · | · | Y | · | · | · | Y | Y | · | Y | Y | · | · | · | · |
| `valid/ruled_table_doc.pdf` | Synthetic | 1 | · | · | · | · | Y | · | · | Y | · | · | · | · | · | · | · |
| `valid/sample_demo.hml` | Synthetic | 1 | · | · | · | Y | · | · | Y | Y | Y | Y | · | · | · | · | · |
| `valid/sample_demo.hwp` | Synthetic | 1 | Y | · | · | · | · | · | Y | Y | Y | Y | · | · | · | · | · |
| `valid/sample_demo.hwpx` | Synthetic | 1 | · | · | Y | · | · | · | Y | Y | Y | Y | · | · | · | · | · |
| `valid/typography_math.hml` | Synthetic | 2 | · | · | · | Y | · | · | Y | · | Y | · | Y | · | · | · | · |
| `valid/typography_math.hwp` | Synthetic | 2 | Y | · | · | · | · | · | Y | · | Y | · | Y | · | · | · | · |
| `valid/typography_math.hwpx` | Synthetic | 2 | · | · | Y | · | · | · | Y | · | Y | · | Y | · | · | · | · |
