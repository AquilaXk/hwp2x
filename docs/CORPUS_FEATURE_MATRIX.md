# `hwp2x` Corpus Feature × Sample Coverage Matrix

Generated deterministically by `scripts/corpus_feature_matrix.py` from `fixtures/samples/MANIFEST.sha256.tsv` using the live `hwp2x` CLI (`info`, `dump`, `to-markdown`, `export-svg`, `import-pdf`). Do not edit manually.

## Feature Coverage Gate Summary

| Feature Dimension | Covered Samples | Minimum Gate | Status |
| :--- | ---: | ---: | :---: |
| HWP 5.0 (`hwp5`) | 30 | >= 28 | **PASS** |
| HWP 3.x (`hwp3`) | 1 | >= 1 | **PASS** |
| HWPX (`hwpx`) | 34 | >= 30 | **PASS** |
| HML (`hml`) | 2 | >= 2 | **PASS** |
| PDF (`pdf`) | 1 | >= 1 | **PASS** |
| External (`external`) | 54 | >= 40 | **PASS** |
| CJK (`cjk`) | 25 | >= 24 | **PASS** |
| Tables (`tables`) | 16 | >= 15 | **PASS** |
| Equations (`equations`) | 8 | >= 6 | **PASS** |
| Hdr/Ftr (`headers_footers`) | 7 | >= 7 | **PASS** |
| Multi-Pg (`multipage`) | 14 | >= 10 | **PASS** |
| Shapes/Charts (`shapes_charts`) | 24 | >= 20 | **PASS** |
| Encrypted (`encrypted`) | 2 | >= 2 | **PASS** |
| ViewText (`viewtext`) | 2 | >= 2 | **PASS** |
| Fail-Closed (`fail_closed`) | 6 | >= 6 | **PASS** |

Total tracked fixtures: **74** (External permissive: **54**, Synthetic valid: **14**, Malformed fail-closed: **6**).

## Per-Sample Feature Matrix

| Fixture | Origin | Pages | HWP 5.0 | HWP 3.x | HWPX | HML | PDF | External | CJK | Tables | Equations | Hdr/Ftr | Multi-Pg | Shapes/Charts | Encrypted | ViewText | Fail-Closed |
| :--- | :--- | ---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `external/hwplib_arc_curve.hwp` | External | 2 | Y | · | · | · | · | Y | · | · | · | · | Y | Y | · | · | · |
| `external/hwplib_bookmark.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwplib_caption.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwplib_chart.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwplib_clickhere_field.hwp` | External | 2 | Y | · | · | · | · | Y | Y | Y | · | · | Y | Y | · | · | · |
| `external/hwplib_compose_char.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwplib_distribution.hwp` | External | 2 | Y | · | · | · | · | Y | Y | Y | · | · | Y | · | · | Y | · |
| `external/hwplib_dutmal.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwplib_equation.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | Y | · | · | · | · | · | · |
| `external/hwplib_fields.hwp` | External | 1 | Y | · | · | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwplib_footnote_endnote.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwplib_grouped_shapes.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwplib_header_footer.hwp` | External | 2 | Y | · | · | · | · | Y | · | · | · | Y | Y | · | · | · | · |
| `external/hwplib_hidden_comment.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwplib_line_rect_ellipse.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwplib_master_page.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwplib_merging_cell.hwp` | External | 1 | Y | · | · | · | · | Y | · | Y | · | · | · | · | · | · | · |
| `external/hwplib_new_number.hwp` | External | 2 | Y | · | · | · | · | Y | · | · | · | · | Y | · | · | · | · |
| `external/hwplib_numbering_levels.hwp` | External | 1 | Y | · | · | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwplib_page_hiding.hwp` | External | 2 | Y | · | · | · | · | Y | · | · | · | · | Y | · | · | · | · |
| `external/hwplib_para_head.hwp` | External | 3 | Y | · | · | · | · | Y | · | · | · | · | Y | Y | · | · | · |
| `external/hwplib_picture.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwplib_polygon.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwplib_table.hwp` | External | 1 | Y | · | · | · | · | Y | · | Y | · | · | · | · | · | · | · |
| `external/hwplib_textbox.hwp` | External | 1 | Y | · | · | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_change_track.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwpxlib_header_footer.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | Y | · | · | · | · | · |
| `external/hwpxlib_highlighted_table.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | Y | · | · | · | · | · | · | · |
| `external/hwpxlib_multi_column.hwpx` | External | 3 | · | · | Y | · | · | Y | · | · | · | · | Y | · | · | · | · |
| `external/hwpxlib_multipara.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwpxlib_nested_rect.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_nested_table.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | Y | · | · | · | Y | · | · | · |
| `external/hwpxlib_page_functions.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwpxlib_pagesize_margin.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwpxlib_para_head.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwpxlib_project_plan.hwpx` | External | 2 | · | · | Y | · | · | Y | Y | Y | · | · | Y | Y | · | · | · |
| `external/hwpxlib_sample1.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_arc.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_buttons.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_combobox.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_compose.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_connectline.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_container.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_curve.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_dutmal.hwpx` | External | 1 | · | · | Y | · | · | Y | Y | · | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_edit.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_ellipse.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_equation.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | Y | · | · | · | · | · | · |
| `external/hwpxlib_simple_line.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_picture.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_polygon.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_rectangle.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
| `external/hwpxlib_simple_table.hwpx` | External | 1 | · | · | Y | · | · | Y | · | Y | · | · | · | · | · | · | · |
| `external/hwpxlib_simple_textart.hwpx` | External | 1 | · | · | Y | · | · | Y | · | · | · | · | · | Y | · | · | · |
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
