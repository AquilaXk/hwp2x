# Contributing to `hwp2x`

Thank you for considering contributing to **`hwp2x`** — a general-purpose, pure-Rust + WebAssembly engine for HWP 5.0, HWP 3.x, HWPX (KS X 6101 / OWPML), HML (HWPML 2.91), and PDF import/export.

## Scope & Issue Policy

`hwp2x` is a personal open-source project. **GitHub Issues are strictly for reproducible bug reports** (crashes, parse/serialization errors, rendering regressions, and CLI/WASM/MCP defects) using the structured [Bug Report template](.github/ISSUE_TEMPLATE/bug_report.yml). All participants are expected to follow our [Code of Conduct](CODE_OF_CONDUCT.md).

## Original Implementation & Licensing Policy (Mandatory)

`hwp2x` is an independent implementation licensed under the Apache License, Version 2.0. All contributions **must** strictly follow these rules:

- Base implementations **only** on publicly available specifications and black-box testing:
  - Hancom HWP 5.0 Binary File Format Specification & HWP 3.x format documentation
  - KS X 6101 (OWPML / HWPX) Standard
  - HWPML 2.91 XML Specification
  - ISO 32000-1 (PDF 1.4–1.7), OASIS ODF 1.2 Manifest Encryption, MS-EMF / MS-WMF, and ECMA-376 OOXML DrawingML
- **Never** copy, translate, or adapt source code from proprietary, copyleft (GPL/AGPL/LGPL), or unlicensed HWP implementations.
- Do not commit copyrighted or confidential `.hwp` / `.hwpx` / `.pdf` sample documents; use synthetic fixtures generated in code or `hwp2x init-sample`.

## Development Prerequisites

- **Rust** stable toolchain (Edition 2024) with `rustfmt` and `clippy`:
  ```bash
  rustup component add rustfmt clippy
  rustup target add wasm32-unknown-unknown
  ```
- **`wasm-bindgen-cli`** matching the `wasm-bindgen` crate version resolved in Cargo:
  ```bash
  WB_VER=$(cargo metadata --format-version 1 --features wasm | jq -r '.packages[] | select(.name == "wasm-bindgen") | .version' | head -n 1)
  cargo install --locked wasm-bindgen-cli --version "$WB_VER"
  ```
- **Node.js 22+** (for WASM Node E2E tests, `@hwp2x/core`, `@hwp2x/editor`, and `hwp2x-studio`).

## Local Verification Checklist

Every pull request must pass the same quality gates enforced by `.github/workflows/ci.yml`:

### 1. Rust Formatting, Linting & Tests

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --doc
```

### 2. WebAssembly & TypeScript SDK

```bash
cargo clippy --lib --target wasm32-unknown-unknown --features wasm -- -D warnings
cargo build --lib --target wasm32-unknown-unknown --release --features wasm
wasm-bindgen --target web --out-dir pkg target/wasm32-unknown-unknown/release/hwp2x.wasm
mkdir -p npm/core/pkg && cp -r pkg/* npm/core/pkg/
node scripts/test_wasm_node.mjs
```

Build the Studio web playground and compile/pack the TypeScript SDK packages (`@hwp2x/core` and `@hwp2x/editor`):

```bash
(cd hwp2x-studio && npm ci && npm run build)
(cd npm/core && npm run build && npm pack --dry-run)
(cd npm/editor && npm run build && npm pack --dry-run)
```

### 3. Visual Parity (<= 2%) & Byte-Reproducible PDF Gate

```bash
cargo build --release --bin hwp2x
./target/release/hwp2x init-sample -o /tmp/sample.hwp
./target/release/hwp2x convert /tmp/sample.hwp -o /tmp/sample.hwpx
./target/release/hwp2x export-png /tmp/sample.hwp -o /tmp/png_hwp --dpi 120
./target/release/hwp2x export-png /tmp/sample.hwpx -o /tmp/png_hwpx --dpi 120
./target/release/hwp2x render-diff /tmp/png_hwp/page_001.png /tmp/png_hwpx/page_001.png --threshold 2.0

# Byte-reproducible PDF verification
./target/release/hwp2x export-pdf /tmp/sample.hwp -o /tmp/out1.pdf --text-as-paths
./target/release/hwp2x export-pdf /tmp/sample.hwp -o /tmp/out2.pdf --text-as-paths
cmp -s /tmp/out1.pdf /tmp/out2.pdf

# DVC public-official profile validation
./target/release/hwp2x validate /tmp/sample.hwp --profile public-official
```

### 4. Performance Benchmarks

```bash
./target/release/hwp2x bench /tmp/sample.hwp --iterations 10
```

## Pull Request Guidelines

1. **Keep changes focused:** One logical feature, bug fix, or optimization per PR.
2. **Write tests:** Include unit tests for parsers/serializers/layout/renderers and regression tests for bug fixes.
3. **Preserve determinism:** Avoid non-deterministic map iteration (`HashMap` where output order matters — prefer `BTreeMap`) or wall-clock timestamps in serialized CFB/ZIP/PDF/SVG outputs.
4. **Commit messages:** Prefer [Conventional Commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `perf:`, `docs:`, `ci:`, `refactor:`, `test:`).
5. **Update `CHANGELOG.md`:** Add a short bullet under `[Unreleased]` for user-visible changes.

## Licensing

By contributing to `hwp2x`, you agree that your contributions will be licensed under the project's [Apache License 2.0](LICENSE).
