# Security Policy

## Supported Versions

Security fixes are backported to the latest minor release series on `main`:

| Version | Supported |
| ------- | --------- |
| 0.3.x (`main`) | Yes |
| < 0.3.0 | No |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues or pull requests.**

Instead, please report them privately using one of the following channels:

1. **GitHub Security Advisories (Preferred):** Use the **Report a vulnerability** button under the repository's **Security -> Advisories** tab.
2. **Direct Maintainer Contact:** If private advisories are unavailable, contact the repository maintainer via the contact link listed on the GitHub profile (`AquilaXk`).

When submitting a report, please include:

- A clear description of the vulnerability and its potential impact.
- Minimal reproduction steps or a proof-of-concept document/input (`.hwp`, `.hwpx`, `.hml`, `.pdf`, or CLI/WASM invocation).
- Affected version or commit hash (`hwp2x --version`) and platform (`native` CLI, Rust library, or `wasm32-unknown-unknown`).
- Any suggested mitigations or patches, if available.

### Response Timeline

- **Initial acknowledgment:** within 48 hours.
- **Triage and severity assessment:** within 7 calendar days.
- **Coordinated disclosure:** we will work with reporters on a fix timeline and credit reporters in the release advisory unless anonymity is requested.

## Security Model & Hardening Scope

`hwp2x` is designed to parse, convert, validate, and render untrusted documents safely in both native and WebAssembly environments:

- **Memory Safety:** Clean-room pure-Rust core avoiding unsafe parsing of binary containers (HWP 5.0 OLE/MS-CFB, HWP 3.x legacy streams, HWPX/ZIP archives, HML XML, PDF 1.4–1.7 streams, EMF/WMF metafiles).
- **Resource & Decompression Bounds:** Deflate/zlib stream inflation, ZIP entry extraction, and PDF import (`PdfResourceProfile`) enforce bounded memory, page counts, and nesting limits to mitigate decompression bombs and stack exhaustion.
- **Cryptography:** Password-protected HWP 5.0 (PBKDF2-HMAC-SHA256 + AES-128/256-CBC), distribution `ViewText` streams (AES-128-ECB), and OASIS ODF 1.2 / HWPX manifest encryption (PBKDF2-HMAC-SHA1/SHA256 + AES-128/256-CBC with checksum verification) are implemented in pure Rust from public specifications.
- **Privacy & Document Hygiene:** `hwp2x redact` and `hwp2x sanitize` strip sensitive text, summary metadata, and optional fields/headers-footers before sharing documents.
- **WASM Sandbox & MCP Server:** WebAssembly builds (`hwp2x_bg.wasm`) execute without ambient filesystem or network access; bugs that bypass path validation or cause panics/DoS in the built-in MCP JSON-RPC server (`hwp2x mcp-serve`) are in scope.

### In-Scope Issues

- Panics, infinite loops, or unbounded memory allocation triggered by crafted HWP 5.0, HWP 3.x, HWPX, HML, PDF, EMF, WMF, or OOXML Chart inputs.
- Path traversal or ZIP-slip vulnerabilities during HWPX extraction, CLI output writing, or MCP file operations.
- Cryptographic implementation bugs (weak padding validation, key derivation defects, or plaintext leakage).
- Incomplete redaction or sanitization in `hwp2x redact` / `hwp2x sanitize`.
- XSS / script injection in `hwp2x to-html`, `export-svg`, or `@hwp2x/editor` / `hwp2x-studio` rendering paths.
