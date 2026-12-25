# Third-Party Notices & Licenses

`hwp2x` is licensed under the [Apache License, Version 2.0](LICENSE) (`Copyright 2026 AquilaXk`).

This project depends only on permissive open-source packages (MIT, Apache-2.0, and BSD-3-Clause) compatible with Apache-2.0, with zero C/C++ native library bindings and zero copyleft dependencies.

## Direct Rust Dependencies (`Cargo.toml`)

### Core Runtime Dependencies

| Crate | Version Spec | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- |
| [`aes`](https://crates.io/crates/aes) | `0.8` | `MIT OR Apache-2.0` | Pure-Rust AES-128/256 block cipher for HWP 5.0 (`ViewText` & password-encrypted streams) and HWPX ODF 1.2 encryption |
| [`base64`](https://crates.io/crates/base64) | `0.22` | `MIT OR Apache-2.0` | Base64 encoding/decoding for SVG/HTML/HML embedded images and JSON/WASM data bridges |
| [`cfb`](https://crates.io/crates/cfb) | `0.11` | `MIT` | MS-CFB v3 OLE2 compound binary container reader for HWP 5.0 |
| [`clap`](https://crates.io/crates/clap) | `4` (`derive`) | `MIT OR Apache-2.0` | Command-line argument parser for the `hwp2x` CLI binary |
| [`flate2`](https://crates.io/crates/flate2) | `1` | `MIT OR Apache-2.0` | Deflate/zlib compression & decompression for HWP 5.0, HWP 3.x, HWPX/ZIP, PDF, and EPUB 3.3 streams |
| [`png`](https://crates.io/crates/png) | `0.17` | `MIT OR Apache-2.0` | Pure-Rust PNG decoder/encoder for embedded document images, PDF Image XObjects, and visual diff artifacts |
| [`quick-xml`](https://crates.io/crates/quick-xml) | `0.37` | `MIT` | High-performance streaming XML parser for HWPX (KS X 6101), HML (HWPML 2.91), OOXML charts, SVG, and XFDF |
| [`serde`](https://crates.io/crates/serde) | `1` (`derive`) | `MIT OR Apache-2.0` | Serialization framework for Document IR, Paint IR v2, query results, MCP JSON-RPC, and WASM payloads |
| [`serde_json`](https://crates.io/crates/serde_json) | `1` | `MIT OR Apache-2.0` | JSON serialization for CLI output, MCP stdio transport, diagnostics, RAG JSONL, and WASM API |
| [`thiserror`](https://crates.io/crates/thiserror) | `2` | `MIT OR Apache-2.0` | Ergonomic `std::error::Error` derive macros for `Hwp2xError` |
| [`tiny-skia`](https://crates.io/crates/tiny-skia) | `0.11` | `BSD-3-Clause` | Pure-Rust 2D anti-aliased software rasterizer powering PNG rendering (native and `wasm32` safe) |
| [`ttf-parser`](https://crates.io/crates/ttf-parser) | `0.25` | `MIT OR Apache-2.0` | Pure-Rust TrueType/OpenType font metrics, shaping tables, and glyph outline reader |
| [`zip`](https://crates.io/crates/zip) | `2` (`deflate`) | `MIT` | Pure-Rust ZIP archive reader/writer for HWPX, DOCX, ODT, and EPUB 3.3 containers |

### Optional Rust Dependencies

| Crate | Version Spec | Feature | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- | :--- |
| [`wasm-bindgen`](https://crates.io/crates/wasm-bindgen) | `0.2` | `wasm` | `MIT OR Apache-2.0` | Rust ↔ JavaScript/WebAssembly bindings for `wasm32-unknown-unknown` |

### Rust Development Dependencies

| Crate | Version Spec | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- |
| [`tempfile`](https://crates.io/crates/tempfile) | `3` | `MIT OR Apache-2.0` | Isolated temporary files/directories for integration and round-trip tests |

## TypeScript & Web Packages

### Published npm Packages (`@hwp2x/core`, `@hwp2x/editor`)

- **`@hwp2x/core`**: **Zero** external runtime npm dependencies.
- **`@hwp2x/editor`**: Depends solely on `@hwp2x/core` (`^0.3.0`); **zero** external runtime npm dependencies.

### Workspace Development Tooling (`hwp2x-studio/package.json`)

| Package | Version Spec | License (SPDX) | Purpose |
| :--- | :--- | :--- | :--- |
| [`typescript`](https://www.npmjs.com/package/typescript) | `^5.7.0` | `Apache-2.0` | TypeScript compiler & `.d.ts` declaration generation for `@hwp2x/core`, `@hwp2x/editor`, and `hwp2x-studio` |
| [`vite`](https://www.npmjs.com/package/vite) | `^6.0.0` | `MIT` | Development server and static bundler for the `hwp2x-studio` web playground |

## License Compatibility

All direct and transitive runtime dependencies use permissive open-source licenses (`MIT`, `Apache-2.0`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, or `Zlib`) compatible with distribution under the Apache License, Version 2.0. Full transitive license metadata can be audited locally via `cargo metadata` and `Cargo.lock`.
