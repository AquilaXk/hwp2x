# Contributing to `hwp2x`

Thank you for considering contributing to **`hwp2x`** — a pure-Rust and WebAssembly engine for HWP 5.0, HWP 3.x, HWPX (KS X 6101 / OWPML), HML (HWPML 2.91), and PDF import/export.

## Scope & Issue Policy

`hwp2x` is a personal open-source project. **GitHub Issues are dedicated to reproducible bug reports** (crashes, parse/serialization errors, rendering regressions, and CLI/WASM/MCP/API defects) using either:

- [Bug Report](.github/ISSUE_TEMPLATE/bug_report.yml) for functional, parser, serializer, API, CLI, WASM, or MCP defects
- [Rendering / Visual Bug](.github/ISSUE_TEMPLATE/visual_regression.yml) for layout, typography, table, equation, chart, or pixel-parity regressions

All participants are expected to follow our [Code of Conduct](CODE_OF_CONDUCT.md).

## Original Implementation & Licensing Policy (Mandatory)

`hwp2x` is an independent implementation licensed under the Apache License, Version 2.0. All contributions **must** follow these rules:

- Base implementations **only** on publicly available specifications and black-box testing:
  - HWP 5.0 Binary File Format Specification & HWP 3.x format documentation
  - KS X 6101 (OWPML / HWPX) Standard
  - HWPML 2.91 XML Specification
  - ISO 32000-1 (PDF 1.4–1.7), OASIS ODF 1.2 Manifest Encryption, MS-EMF / MS-WMF, and ECMA-376 OOXML DrawingML
- **Never** copy, translate, or adapt source code from proprietary, copyleft (GPL/AGPL/LGPL), or unlicensed implementations.
- Do not commit copyrighted or confidential `.hwp` / `.hwpx` / `.pdf` sample documents; use self-authored deterministic fixtures registered in `fixtures/samples/MANIFEST.sha256.tsv` or `hwp2x init-sample`.

## Development Prerequisites

- **Rust** 1.88+ stable toolchain (Edition 2024) with `rustfmt` and `clippy`:
  ```bash
  rustup component add rustfmt clippy
  rustup target add wasm32-unknown-unknown
  ```
- **Python 3** (stdlib only — required for `scripts/hygiene_audit.py` and `scripts/public_api_snapshot.py`).
- **`wasm-bindgen-cli`** matching the `wasm-bindgen` crate version resolved in Cargo:
  ```bash
  WB_VER=$(cargo metadata --format-version 1 --features wasm | jq -r '.packages[] | select(.name == "wasm-bindgen") | .version' | head -n 1)
  cargo install --locked wasm-bindgen-cli --version "$WB_VER"
  ```
- **Node.js 22+** (for WASM Node E2E tests and `hwp2x-studio`).
- **`cargo-semver-checks`** (optional locally; enforced in CI):
  ```bash
  cargo install --locked cargo-semver-checks --version 0.52.0
  ```

## Local Verification Checklist

Every pull request must pass the same quality gates enforced by `.github/workflows/ci.yml` and `.github/workflows/regression.yml`:

### 1. Hygiene Audit, Rust Formatting, Linting, Tests, Docs & API/SemVer Guards

```bash
python3 scripts/hygiene_audit.py
cargo fmt --all -- --check
RUSTFLAGS="-D warnings" cargo clippy --all-targets --all-features -- -D warnings
RUSTFLAGS="-D warnings" cargo check --no-default-features
RUSTFLAGS="-D warnings" cargo check --all-features
HWP2X_REQUIRE_CORPUS=1 RUSTFLAGS="-D warnings" cargo test --all-targets
RUSTFLAGS="-D warnings" cargo test --doc
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
python3 scripts/public_api_snapshot.py --check
bash scripts/run_semver_checks.sh
cargo package --no-verify
```

If an intentional, SemVer-compatible change alters the core library public API, refresh the committed snapshot and review the diff before committing:

```bash
python3 scripts/public_api_snapshot.py --update
git diff docs/api/public-api.snapshot.txt
```

### 2. WebAssembly & Studio Playground

```bash
cargo clippy --lib --target wasm32-unknown-unknown --no-default-features --features wasm -- -D warnings
cargo build --lib --target wasm32-unknown-unknown --release --no-default-features --features wasm
wasm-bindgen --target web --out-dir pkg target/wasm32-unknown-unknown/release/hwp2x.wasm
node scripts/test_wasm_node.mjs
```

Build the local Studio web playground:

```bash
(cd hwp2x-studio && npm ci && npm run build)
```

### 3. Tracked Corpus Visual Parity (<= 2%) & Byte-Reproducible PDF Gate

```bash
cargo build --release --bin hwp2x
python3 scripts/hygiene_audit.py --verify-corpus
bash scripts/visual_diff_corpus.sh

# Additional 120 DPI sample round-trip, deterministic PDF, and public-official validation
./target/release/hwp2x init-sample -o /tmp/sample.hwp
./target/release/hwp2x convert /tmp/sample.hwp -o /tmp/sample.hwpx
./target/release/hwp2x export-png /tmp/sample.hwp -o /tmp/png_hwp --dpi 120
./target/release/hwp2x export-png /tmp/sample.hwpx -o /tmp/png_hwpx --dpi 120
./target/release/hwp2x render-diff /tmp/png_hwp/page_001.png /tmp/png_hwpx/page_001.png --threshold 2.0

./target/release/hwp2x export-pdf /tmp/sample.hwp -o /tmp/out1.pdf --text-as-paths
./target/release/hwp2x export-pdf /tmp/sample.hwp -o /tmp/out2.pdf --text-as-paths
cmp -s /tmp/out1.pdf /tmp/out2.pdf

./target/release/hwp2x validate /tmp/sample.hwp --profile public-official
./target/release/hwp2x validate /tmp/sample.hwpx --profile public-official
```

### 4. Performance Benchmarks

```bash
./target/release/hwp2x bench fixtures/samples/valid/multipage_report.hwp --iterations 10
```

## Pull Request Guidelines

1. **Keep changes focused:** One logical bug fix, feature, or optimization per PR, linked to its issue (`Fixes #...`) when applicable.
2. **Write regression tests first:** Add a failing test that reproduces the reported bug before applying the fix.
3. **Preserve determinism:** Avoid non-deterministic map iteration (`HashMap` where output order matters — prefer `BTreeMap`) or wall-clock timestamps in serialized CFB/ZIP/PDF/SVG outputs.
4. **Commit messages:** Follow [Conventional Commits](https://www.conventionalcommits.org/) (`fix:`, `feat:`, `perf:`, `docs:`, `ci:`, `refactor:`, `test:`).
5. **Update `CHANGELOG.md`:** Add a short bullet under `[Unreleased]` for user-visible changes.

## Licensing

By contributing to `hwp2x`, you agree that your contributions will be licensed under the project's [Apache License 2.0](LICENSE).
