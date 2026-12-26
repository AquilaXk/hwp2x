# Third-Party Notices & Licenses

`hwp2x` is licensed under the [Apache License, Version 2.0](LICENSE) (`Copyright 2026 AquilaXk`).

This project depends only on permissive open-source packages (MIT, Apache-2.0, and BSD-3-Clause) compatible with Apache-2.0, with zero C/C++ native library bindings and zero copyleft dependencies.

## Direct Rust Dependencies (`Cargo.toml`)

### Core Runtime Dependencies

| Crate | Version Spec | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- |
| [`aes`](https://crates.io/crates/aes) | `0.9` | `MIT OR Apache-2.0` | Pure-Rust AES-128/256 block cipher for HWP 5.0 (`ViewText` & password-encrypted streams) and HWPX ODF 1.2 encryption |
| [`base64`](https://crates.io/crates/base64) | `0.23` | `MIT OR Apache-2.0` | Base64 encoding/decoding for SVG/HTML/HML embedded images and JSON/WASM data bridges |
| [`cfb`](https://crates.io/crates/cfb) | `0.16` | `MIT` | MS-CFB v3 OLE2 compound binary container reader for HWP 5.0 |
| [`flate2`](https://crates.io/crates/flate2) | `1` | `MIT OR Apache-2.0` | Deflate/zlib compression & decompression for HWP 5.0, HWP 3.x, HWPX/ZIP, PDF, and EPUB 3.3 streams |
| [`getrandom`](https://crates.io/crates/getrandom) | `0.4` | `MIT OR Apache-2.0` | OS / Web Crypto CSPRNG entropy for password-encrypted HWP 5.0 and HWPX salt/IV generation |
| [`png`](https://crates.io/crates/png) | `0.17` | `MIT OR Apache-2.0` | Pure-Rust PNG decoder/encoder for embedded document images, PDF Image XObjects, and visual diff artifacts |
| [`quick-xml`](https://crates.io/crates/quick-xml) | `0.42` | `MIT` | High-performance streaming XML parser for HWPX (KS X 6101), HML (HWPML 2.91), OOXML charts, SVG, and XFDF |
| [`serde`](https://crates.io/crates/serde) | `1` (`derive`) | `MIT OR Apache-2.0` | Serialization framework for Document IR, Paint IR v2, query results, MCP JSON-RPC, and WASM payloads |
| [`serde_json`](https://crates.io/crates/serde_json) | `1` | `MIT OR Apache-2.0` | JSON serialization for CLI output, MCP stdio transport, diagnostics, RAG JSONL, and WASM API |
| [`thiserror`](https://crates.io/crates/thiserror) | `2` | `MIT OR Apache-2.0` | Ergonomic `std::error::Error` derive macros for `Hwp2xError` |
| [`tiny-skia`](https://crates.io/crates/tiny-skia) | `0.11` | `BSD-3-Clause` | Pure-Rust 2D anti-aliased software rasterizer powering PNG rendering (native and `wasm32` safe) |
| [`ttf-parser`](https://crates.io/crates/ttf-parser) | `0.25` | `MIT OR Apache-2.0` | Pure-Rust TrueType/OpenType font metrics, shaping tables, and glyph outline reader |
| [`zip`](https://crates.io/crates/zip) | `9` (`default-features = false`) | `MIT` | Pure-Rust ZIP archive container indexing paired with explicit `flate2` DEFLATE handling |

### Optional Rust Dependencies

| Crate | Version Spec | Feature | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- | :--- |
| [`clap`](https://crates.io/crates/clap) | `4` (`derive`) | `cli` *(default)* | `MIT OR Apache-2.0` | Command-line argument parser for the `hwp2x` CLI binary (omitted when `default-features = false`) |
| [`wasm-bindgen`](https://crates.io/crates/wasm-bindgen) | `0.2` | `wasm` | `MIT OR Apache-2.0` | Rust ↔ JavaScript/WebAssembly bindings for `wasm32-unknown-unknown` |

### Rust Development Dependencies

| Crate | Version Spec | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- |
| [`tempfile`](https://crates.io/crates/tempfile) | `3` | `MIT OR Apache-2.0` | Isolated temporary files/directories for integration and round-trip tests |

## Local Studio Playground Tooling (`hwp2x-studio/package.json`)

| Package | Version Spec | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- |
| [`typescript`](https://github.com/microsoft/TypeScript) | `^5.7.0` | `Apache-2.0` | TypeScript type-checking for `hwp2x-studio` and `hwp2x-shared` |
| [`vite`](https://github.com/vitejs/vite) | `^6.0.0` | `MIT` | Development server and static bundler for the `hwp2x-studio` web playground |

## Tracked Sample Fixtures (`fixtures/samples/`)

Tracked regression, visual parity, and fail-closed adversarial fixtures under `fixtures/samples/` are strictly separated into self-authored synthetic fixtures (`valid/`, `malformed/`) and pinned permissive-licensed external real-world fixtures (`external/`). No proprietary or unlicensed documents are committed to this repository.

| Directory | Contents | Source / Provenance | License (SPDX) | Verification |
| :--- | :--- | :--- | :--- | :--- |
| `fixtures/samples/valid/` | 14 self-authored deterministic HWP 5.0, HWP 3.x, HWPX, HML, encrypted (`123456`), ViewText distribution, chart/shape, and PDF fixtures | `self-authored:examples/gen_tracked_fixtures.rs` | `Apache-2.0` | `fixtures/samples/MANIFEST.sha256.tsv` |
| `fixtures/samples/malformed/` | 6 self-authored adversarial inputs (truncated CFB/HWP3, corrupt ZIP/PDF, XXE `<!DOCTYPE>` HML, tiny DEFLATE bomb) | `self-authored:examples/gen_tracked_fixtures.rs` | `Apache-2.0` | `fixtures/samples/MANIFEST.sha256.tsv` |
| `fixtures/samples/external/` (25 HWP 5.0) | 25 real-world HWP 5.0 fixtures (`hwplib_table.hwp`, `hwplib_merging_cell.hwp`, `hwplib_equation.hwp`, `hwplib_header_footer.hwp`, `hwplib_footnote_endnote.hwp`, `hwplib_distribution.hwp`, `hwplib_picture.hwp`, `hwplib_textbox.hwp`, `hwplib_chart.hwp`, `hwplib_fields.hwp`, `hwplib_clickhere_field.hwp`, `hwplib_numbering_levels.hwp`, `hwplib_para_head.hwp`, `hwplib_master_page.hwp`, `hwplib_caption.hwp`, `hwplib_bookmark.hwp`, `hwplib_dutmal.hwp`, `hwplib_compose_char.hwp`, `hwplib_hidden_comment.hwp`, `hwplib_new_number.hwp`, `hwplib_page_hiding.hwp`, `hwplib_line_rect_ellipse.hwp`, `hwplib_polygon.hwp`, `hwplib_arc_curve.hwp`, `hwplib_grouped_shapes.hwp`) | [`neolord0/hwplib`](https://github.com/neolord0/hwplib) @ commit `db5269ff723e88626403e3f2b7335ef77213b4f9` | `Apache-2.0` | `fixtures/samples/MANIFEST.sha256.tsv` |
| `fixtures/samples/external/` (29 HWPX) | 29 real-world HWPX fixtures (`hwpxlib_simple_table.hwpx`, `hwpxlib_nested_table.hwpx`, `hwpxlib_highlighted_table.hwpx`, `hwpxlib_simple_equation.hwpx`, `hwpxlib_header_footer.hwpx`, `hwpxlib_pagesize_margin.hwpx`, `hwpxlib_change_track.hwpx`, `hwpxlib_multi_column.hwpx`, `hwpxlib_page_functions.hwpx`, `hwpxlib_para_head.hwpx`, `hwpxlib_multipara.hwpx`, `hwpxlib_project_plan.hwpx`, `hwpxlib_sample1.hwpx`, `hwpxlib_nested_rect.hwpx`, `hwpxlib_simple_container.hwpx`, `hwpxlib_simple_picture.hwpx`, `hwpxlib_simple_textart.hwpx`, `hwpxlib_simple_dutmal.hwpx`, `hwpxlib_simple_compose.hwpx`, `hwpxlib_simple_buttons.hwpx`, `hwpxlib_simple_combobox.hwpx`, `hwpxlib_simple_edit.hwpx`, `hwpxlib_simple_line.hwpx`, `hwpxlib_simple_connectline.hwpx`, `hwpxlib_simple_rectangle.hwpx`, `hwpxlib_simple_ellipse.hwpx`, `hwpxlib_simple_polygon.hwpx`, `hwpxlib_simple_arc.hwpx`, `hwpxlib_simple_curve.hwpx`) | [`neolord0/hwpxlib`](https://github.com/neolord0/hwpxlib) @ commit `5c41a49b6af635cc2e9fa36f3b85f737e69ffb2b` | `Apache-2.0` | `fixtures/samples/MANIFEST.sha256.tsv` |

Every tracked file's exact byte size, SHA-256 digest, provenance source, license, and category are pinned in [`fixtures/samples/MANIFEST.sha256.tsv`](fixtures/samples/MANIFEST.sha256.tsv) and enforced by `python3 scripts/hygiene_audit.py --verify-corpus` and `tests/tracked_corpus_suite.rs`. See [`PROVENANCE.md`](PROVENANCE.md) for the specification boundary attestation.

## License Compatibility

All direct and transitive runtime dependencies use permissive open-source licenses (`MIT`, `Apache-2.0`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, or `Zlib`) compatible with distribution under the Apache License, Version 2.0. Full transitive license metadata can be audited locally via `cargo metadata`, `cargo deny check`, and `Cargo.lock`.
