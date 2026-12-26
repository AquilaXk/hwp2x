# Engineering Provenance & Specification Boundary (`hwp2x`)

## 1. Independent Specification-Driven Implementation

`hwp2x` is an independent pure-Rust document engine licensed under the [Apache License, Version 2.0](LICENSE) (`Copyright 2026 AquilaXk`).

- **Pure-Rust, Zero Native C/C++ Bindings**: All parsing, serialization, layout, pagination, rasterization, and PDF/SVG/HTML5/EPUB rendering run in memory-safe Rust (`#![forbid(unsafe_code)]` on the native library target) with zero C/C++ `-sys` crates and zero copyleft dependencies (enforced by [`deny.toml`](deny.toml)).
- **Specification- and Reference-Informed Methodology**:
  1. **Specification & Reference Study Stage**: Binary record tags, stream framing, container limits, typography rules, formula DAG semantics, algorithmic flows, and round-trip invariants are derived from public file format standards, empirical black-box conformance tests, and study of reference source code, logic, and algorithms.
  2. **Independent Implementation Stage**: All library, CLI, and WASM code is authored independently from scratch with zero code copying, direct translation, or mechanical porting of external implementations.
  3. **No Copyleft Code Copying**: External `GPL-*`, `LGPL-*`, `AGPL-*`, and `MPL-*` codebases are never copied, translated, or mechanically ported into `hwp2x`.

## 2. Public Format Specifications Referenced

- **HWP 5.0 Binary Format**: MS-CFB v3 OLE2 compound binary container (`[MS-CFB]`), tagged record stream framing, zlib/DEFLATE stream compression, AES-128-ECB `ViewText` distribution streams, and PBKDF2/AES-CBC password encryption.
- **Legacy HWP 3.x Binary Format**: `HWP Document File V3.00` container framing, KSSM Johab Hangul & KSC 5601 code tables, and legacy compressed body streams.
- **HWPX (KS X 6101 / OWPML)**: Open XML Word Processor Markup Language over PKWARE ZIP / OCF containers, ODF 1.2 PBKDF2-SHA256 AES-CBC entry encryption, and namespace-validated XML schemas.
- **HML 2.x (HWPML 2.91)**: Single-file XML document interchange structure with strict fail-closed DTD/XXE rejection.
- **ISO 32000-1 (PDF 1.4–1.7)**: Deterministic PDF export and bounded PDF import (`editable` and `fidelity` profiles).
- **Interchange & Typography Standards**: ECMA-376 OOXML (DOCX / DrawingML Charts), ODF 1.3 (ODT), RTF 1.9, EPUB 3.3, `[MS-EMF]` / `[MS-WMF]`, ISO/IEC 14496-22 OpenType / OFF, and Unicode UAX #14 / UAX #29 / UAX #50.

## 3. Tracked Sample Corpus (`fixtures/samples/`)

Tracked regression, parity, and adversarial fixtures under `fixtures/samples/` are cleanly separated into two verified groups, both strictly `Apache-2.0` licensed and pinned in [`fixtures/samples/MANIFEST.sha256.tsv`](fixtures/samples/MANIFEST.sha256.tsv):

- **Self-Authored Synthetic Corpus (`valid/` + `malformed/`, 20 files):** Reproducible byte-for-byte via [`examples/gen_tracked_fixtures.rs`](examples/gen_tracked_fixtures.rs) (`self-authored:...` provenance).
- **External Permissive Real-World Corpus (`external/`, 54 files):** 25 HWP 5.0 fixtures from [`neolord0/hwplib`](https://github.com/neolord0/hwplib) (`Apache-2.0`, pinned commit `db5269ff723e88626403e3f2b7335ef77213b4f9`) and 29 HWPX fixtures from [`neolord0/hwpxlib`](https://github.com/neolord0/hwpxlib) (`Apache-2.0`, pinned commit `5c41a49b6af635cc2e9fa36f3b85f737e69ffb2b`), pinned as `github:<owner>/<repo>@<40-char-sha>:<path>` (exact byte sizes, SHA-256 digests, and upstream paths listed in [`fixtures/samples/MANIFEST.sha256.tsv`](fixtures/samples/MANIFEST.sha256.tsv)).
- **Automated Verification**:
  - `python3 scripts/hygiene_audit.py --verify-corpus` enforces exact manifest checksums, byte sizes, allowed permissive licenses, strict synthetic vs external provenance rules, zero duplicate hashes, and zero untracked files.
  - `HWP2X_REQUIRE_CORPUS=1 cargo test --test tracked_corpus_suite` validates every synthetic and external fixture end-to-end (parsing, rendering, all-page cross-format visual parity `<= 2.0%`, password decryption, and fail-closed adversarial rejection).
  - `python3 scripts/check_visual_ratchet.py --check --require-pdftoppm` enforces independent Poppler `pdftoppm` cross-rasterizer parity and per-page SSIM/FG/IoU quality ratchets against `docs/visual-baseline.json`.
- **Attribution**: See [`THIRD_PARTY.md`](THIRD_PARTY.md) for direct dependency licenses and tracked corpus attribution.
