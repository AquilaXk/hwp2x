#!/usr/bin/env python3
"""Comprehensive Hygiene, Safety, Brand/AI-Trace, and Tracked Corpus Auditor for hwp2x.

Backports the lexer-aware production Rust scanner from docx4 and the manifest/brand/safety
gates from pptx5 and xlsx6, adapted for the single-crate hwp2x repository.

Audits:
  1. Crate root safety: `src/lib.rs` enforces `#![forbid(unsafe_code)]` (or wasm32 cfg_attr
     form) with zero `allow(unsafe_code)` and zero `unsafe` keywords in prod `src/`.
  2. Production panic/unwrap ban: zero `.unwrap()`, `.expect(`, `panic!(`, `todo!(`, or
     `unimplemented!(` in production `src/**/*.rs` (lexer-aware comment/string and
     `#[cfg(test)]` stripping; excludes `**/tests.rs`).
  3. Zero AI traces across `src/`, docs, and `scripts/`.
  4. Zero commercial app brand names across `README.md`, `README.ko.md`, `docs/*.md`,
     `docs/specs/*.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `PROVENANCE.md`,
     `THIRD_PARTY.md`, and `scripts/*` (with explicit standard & wire-protocol allowlist).
  5. Strict `fixtures/samples/MANIFEST.sha256.tsv` verification:
     exact 6-column TSV header, allowed permissive licenses, exact byte sizes & SHA-256
     digests, zero untracked files under `fixtures/samples/`, zero duplicate SHA-256 hashes.
"""

from __future__ import annotations

import argparse
import hashlib
import pathlib
import re
import sys
from typing import List, Tuple

ROOT = pathlib.Path(__file__).resolve().parent.parent
SRC_DIR = ROOT / "src"
CORPUS_DIR = ROOT / "fixtures" / "samples"
MANIFEST_PATH = CORPUS_DIR / "MANIFEST.sha256.tsv"
MANIFEST_HEADER = "rel_path\tsize_bytes\tsha256\tsource\tlicense\tcategory"

ALLOWED_FIXTURE_LICENSES = {
    "Apache-2.0",
    "MIT",
    "MIT OR Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "CC0-1.0",
    "OFL-1.1",
}

ALLOWED_FIXTURE_CATEGORIES = {
    "hwp5",
    "hwp3",
    "hwpx",
    "hml",
    "pdf",
    "adversarial",
}

MAX_CORPUS_TOTAL_BYTES = 4 * 1024 * 1024  # 4 MiB ceiling for tracked corpus
MIN_CORPUS_FILES = 60
MIN_EXTERNAL_CORPUS_FILES = 40
EXTERNAL_SOURCE_RE = re.compile(r"^github:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}:.+$")

# Stored as split fragments so this audit script itself stays free of raw forbidden tokens.
AI_TRACE_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("co-authored-by", re.compile(r"co-" + r"authored-by", re.IGNORECASE)),
    ("generated-with", re.compile(r"generated\s+" + r"with\s+", re.IGNORECASE)),
    ("ai-brand-c", re.compile(r"\bclau" + r"de\b", re.IGNORECASE)),
    ("ai-brand-g", re.compile(r"\b(?:chat)?g" + r"pt(?:-[0-9a-z.]+)?\b", re.IGNORECASE)),
    ("ai-brand-x", re.compile(r"\bcod" + r"ex\b", re.IGNORECASE)),
    ("clean-room-phrase", re.compile(r"\bclean-" + r"room\b", re.IGNORECASE)),
]

COMMERCIAL_APP_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("brand-h-en", re.compile(r"\bHan" + r"com\b", re.IGNORECASE)),
    ("brand-h-office", re.compile(r"\bHangul\s+" + r"Office\b", re.IGNORECASE)),
    ("brand-h-kr-corp", re.compile("한글과" + "컴퓨터")),
    ("brand-h-kr", re.compile("한" + "컴")),
    ("brand-ms-word", re.compile(r"\bMicrosoft\s+" + r"Word\b", re.IGNORECASE)),
    ("brand-ms-office", re.compile(r"\bMicrosoft\s+" + r"Office\b", re.IGNORECASE)),
    ("brand-ms-excel", re.compile(r"\bMicrosoft\s+" + r"Excel\b", re.IGNORECASE)),
    ("brand-excel", re.compile(r"\bEx" + r"cel\b", re.IGNORECASE)),
    ("brand-powerpoint", re.compile(r"\bPower" + r"Point\b", re.IGNORECASE)),
    ("brand-libreoffice", re.compile(r"\bLibre" + r"Office\b", re.IGNORECASE)),
    ("brand-onlyoffice", re.compile(r"\bONLY" + r"OFFICE\b", re.IGNORECASE)),
    ("brand-google-docs", re.compile(r"\bGoogle\s+" + r"Docs\b", re.IGNORECASE)),
    ("brand-adobe", re.compile(r"\bAdo" + r"be\b", re.IGNORECASE)),
    ("brand-apple-pages", re.compile(r"\bApple\s+" + r"Pages\b", re.IGNORECASE)),
    ("brand-wps", re.compile(r"\bWPS\s+" + r"Office\b", re.IGNORECASE)),
    ("brand-visualtools", re.compile(r"\bVisual" + r"Tools\b", re.IGNORECASE)),
    ("ext-ref-author", re.compile(r"edw" + r"ard", re.IGNORECASE)),
    ("ext-ref-engine", re.compile(r"\brh" + r"wp\b", re.IGNORECASE)),
]

# Explicit standard / XML namespace / wire-protocol allowlist (must not trigger brand errors).
WIRE_PROTOCOL_ALLOWLIST = (
    "http://www." + "han" + "com.co.kr/hwpml/",
    "https://www." + "han" + "com.co.kr/hwpml/",
    "www." + "han" + "com.co.kr/hwpml/",
    "application/vnd." + "han" + "com.",
    "schemas.microsoft.com/office/",
    "application/vnd.ms-excel",
    "application/vnd.ms-powerpoint",
    "application/vnd.openxmlformats-officedocument",
    "xmlns:hwpml",
    "HWP 5.0",
    "HWP 3.x",
    "HWPX",
    "HWPML",
    "OWPML",
    "KS X 6101",
    "MS-CFB",
    "MS-EMF",
    "MS-WMF",
    "OOXML",
    "PDF",
    "DOCX",
    "ODT",
    "RTF",
)


def strip_comments_and_split_tests(src: str) -> Tuple[int, int, List[Tuple[int, str]]]:
    """Lexer-aware Rust line classifier adapted from docx4.

    Strips line comments, nested block comments, normal/raw string literals, and
    `#[cfg(test)]` items/modules.
    Returns:
      (prod_code_loc, test_code_loc, prod_lines_with_lineno)
    """
    lines = src.splitlines()
    n = len(lines)
    in_block_comment = 0
    in_raw_str = False
    raw_hashes = 0

    has_code = [False] * n
    clean_lines: List[str] = [""] * n

    for idx, line in enumerate(lines):
        i = 0
        m = len(line)
        out: List[str] = []
        in_str = False
        while i < m:
            ch = line[i]
            nxt = line[i + 1] if i + 1 < m else ""
            if in_block_comment > 0:
                if ch == "/" and nxt == "*":
                    in_block_comment += 1
                    i += 2
                elif ch == "*" and nxt == "/":
                    in_block_comment -= 1
                    i += 2
                else:
                    i += 1
                continue
            if in_raw_str:
                if ch == '"':
                    end_h = 0
                    while i + 1 + end_h < m and line[i + 1 + end_h] == "#":
                        end_h += 1
                    if end_h >= raw_hashes:
                        in_raw_str = False
                        out.append('"')
                        i += 1 + raw_hashes
                        continue
                i += 1
                continue
            if in_str:
                if ch == "\\":
                    i += 2
                    continue
                if ch == '"':
                    in_str = False
                i += 1
                continue

            if ch == "/" and nxt == "/":
                break
            if ch == "/" and nxt == "*":
                in_block_comment += 1
                i += 2
                continue
            if (ch == "r" or (ch == "b" and nxt == "r")) and i + 1 < m:
                j = i + (2 if ch == "b" else 1)
                h = 0
                while j < m and line[j] == "#":
                    h += 1
                    j += 1
                if j < m and line[j] == '"':
                    in_raw_str = True
                    raw_hashes = h
                    out.append('"')
                    i = j + 1
                    continue
            if ch == '"':
                in_str = True
                out.append('"')
                i += 1
                continue
            out.append(ch)
            i += 1
        cleaned = "".join(out).strip()
        clean_lines[idx] = cleaned
        if cleaned:
            has_code[idx] = True

    # Track #[cfg(test)] item brace spans
    in_cfg_test_attr = False
    cfg_test_active = False
    brace_depth = 0
    saw_open_brace = False
    is_test_line = [False] * n

    for idx, cl in enumerate(clean_lines):
        if not cfg_test_active and not in_cfg_test_attr:
            if "#[cfg(test)]" in cl:
                in_cfg_test_attr = True
                is_test_line[idx] = True
                if "{" in cl or cl.endswith(";"):
                    cfg_test_active = True
                    in_cfg_test_attr = False
                    brace_depth = cl.count("{") - cl.count("}")
                    saw_open_brace = "{" in cl
                    if (saw_open_brace and brace_depth <= 0) or (
                        not saw_open_brace and cl.endswith(";")
                    ):
                        cfg_test_active = False
                continue
        elif in_cfg_test_attr:
            is_test_line[idx] = True
            if not cl or cl.startswith("#["):
                continue
            cfg_test_active = True
            in_cfg_test_attr = False
            brace_depth = cl.count("{") - cl.count("}")
            saw_open_brace = "{" in cl
            if (saw_open_brace and brace_depth <= 0) or (
                not saw_open_brace and cl.endswith(";")
            ):
                cfg_test_active = False
            continue
        elif cfg_test_active:
            is_test_line[idx] = True
            if "{" in cl:
                saw_open_brace = True
            brace_depth += cl.count("{") - cl.count("}")
            if (saw_open_brace and brace_depth <= 0) or (
                not saw_open_brace and cl.endswith(";")
            ):
                cfg_test_active = False
            continue

    prod_code = 0
    test_code = 0
    prod_lines: List[Tuple[int, str]] = []
    for idx in range(n):
        if is_test_line[idx]:
            if has_code[idx]:
                test_code += 1
        else:
            if has_code[idx]:
                prod_code += 1
                prod_lines.append((idx + 1, clean_lines[idx]))
    return prod_code, test_code, prod_lines


def verify_corpus_manifest() -> tuple[int, int, list[str]]:
    """Verify fixtures/samples/MANIFEST.sha256.tsv and every tracked file on disk."""
    issues: list[str] = []
    if not CORPUS_DIR.is_dir():
        return 0, 0, ["fixtures/samples: missing tracked sample corpus directory"]
    if not MANIFEST_PATH.is_file():
        return 0, 0, ["fixtures/samples/MANIFEST.sha256.tsv: missing SHA-256 manifest"]

    raw_lines = MANIFEST_PATH.read_text(encoding="utf-8").splitlines()
    if not raw_lines or raw_lines[0] != MANIFEST_HEADER:
        issues.append(
            f"fixtures/samples/MANIFEST.sha256.tsv:1: invalid header "
            f"(expected '{MANIFEST_HEADER}')"
        )
        return 0, 0, issues

    manifest_paths: set[pathlib.Path] = set()
    seen_sha: dict[str, str] = {}
    verified = 0
    external_verified = 0
    total_bytes = 0

    for lineno, line in enumerate(raw_lines[1:], start=2):
        if not line.strip():
            continue
        cols = line.split("\t")
        if len(cols) != 6:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: "
                f"expected 6 TSV columns, got {len(cols)}"
            )
            continue

        rel_path, size_str, expected_sha, source, lic, category = cols
        if not rel_path or rel_path.startswith("/") or ".." in pathlib.PurePosixPath(rel_path).parts:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: unsafe rel_path '{rel_path}'"
            )
            continue
        if lic not in ALLOWED_FIXTURE_LICENSES:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: "
                f"disallowed license '{lic}' for {rel_path}"
            )
        if category not in ALLOWED_FIXTURE_CATEGORIES:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: "
                f"unknown category '{category}' for {rel_path}"
            )
        if not source.strip():
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: empty source for {rel_path}"
            )
        elif rel_path.startswith("external/"):
            if not EXTERNAL_SOURCE_RE.match(source.strip()):
                issues.append(
                    f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: external fixture '{rel_path}' "
                    "must pin source as 'github:<owner>/<repo>@<40-char-sha>:<path>'"
                )
        elif rel_path.startswith(("valid/", "malformed/")):
            if not source.strip().startswith("self-authored:"):
                issues.append(
                    f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: synthetic fixture '{rel_path}' "
                    "must declare 'self-authored:...' provenance"
                )
        if not re.fullmatch(r"[0-9a-f]{64}", expected_sha):
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: "
                f"invalid SHA-256 digest '{expected_sha}' for {rel_path}"
            )

        target = CORPUS_DIR / rel_path
        resolved = target.resolve()
        if resolved in manifest_paths:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: duplicate path '{rel_path}'"
            )
            continue
        manifest_paths.add(resolved)

        if not target.is_file():
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: missing file {rel_path}"
            )
            continue

        data = target.read_bytes()
        total_bytes += len(data)
        if str(len(data)) != size_str:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: size mismatch for {rel_path} "
                f"(manifest={size_str}, actual={len(data)})"
            )
            continue

        actual_sha = hashlib.sha256(data).hexdigest()
        if actual_sha != expected_sha:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: SHA-256 mismatch for {rel_path} "
                f"(manifest={expected_sha}, actual={actual_sha})"
            )
            continue

        if actual_sha in seen_sha:
            issues.append(
                f"fixtures/samples/MANIFEST.sha256.tsv:{lineno}: duplicate SHA-256 hash "
                f"({rel_path} == {seen_sha[actual_sha]})"
            )
            continue
        seen_sha[actual_sha] = rel_path
        verified += 1
        if rel_path.startswith("external/"):
            external_verified += 1

    for disk_file in sorted(CORPUS_DIR.rglob("*")):
        if disk_file.is_file() and disk_file.resolve() != MANIFEST_PATH.resolve():
            if disk_file.resolve() not in manifest_paths:
                rel = disk_file.relative_to(CORPUS_DIR).as_posix()
                issues.append(
                    f"fixtures/samples/{rel}: untracked file not listed in MANIFEST.sha256.tsv"
                )

    if verified < MIN_CORPUS_FILES:
        issues.append(
            f"fixtures/samples/MANIFEST.sha256.tsv: expected >= {MIN_CORPUS_FILES} fixtures, "
            f"found {verified}"
        )
    if external_verified < MIN_EXTERNAL_CORPUS_FILES:
        issues.append(
            f"fixtures/samples/MANIFEST.sha256.tsv: expected >= {MIN_EXTERNAL_CORPUS_FILES} "
            f"external permissive fixtures under external/, found {external_verified}"
        )
    if total_bytes > MAX_CORPUS_TOTAL_BYTES:
        issues.append(
            f"fixtures/samples: total corpus size {total_bytes} bytes exceeds "
            f"{MAX_CORPUS_TOTAL_BYTES} bytes (1 MiB) ceiling"
        )

    return verified, total_bytes, issues


def strip_wire_protocol_literals(line: str) -> str:
    cleaned = line
    for token in WIRE_PROTOCOL_ALLOWLIST:
        cleaned = cleaned.replace(token, "")
    return cleaned


def scan_ai_traces(rel: str, text: str) -> list[str]:
    hits: list[str] = []
    for lineno, line in enumerate(text.splitlines(), 1):
        for label, pat in AI_TRACE_PATTERNS:
            m = pat.search(line)
            if m:
                hits.append(f"{rel}:{lineno}: forbidden AI-trace token '{m.group(0)}' ({label})")
    return hits


def scan_commercial_brands(rel: str, text: str) -> list[str]:
    hits: list[str] = []
    for lineno, line in enumerate(text.splitlines(), 1):
        sanitized = strip_wire_protocol_literals(line)
        for label, pat in COMMERCIAL_APP_PATTERNS:
            m = pat.search(sanitized)
            if m:
                hits.append(
                    f"{rel}:{lineno}: forbidden commercial app name '{m.group(0)}' ({label})"
                )
    return hits


def audit_code_safety() -> tuple[int, int, int, list[str]]:
    """Audit src/ for forbid(unsafe_code), unsafe, unwrap/expect/panic/todo/unimplemented, and AI traces."""
    issues: list[str] = []
    lib_rs = SRC_DIR / "lib.rs"
    if not lib_rs.is_file():
        issues.append("src/lib.rs: missing crate root")
    else:
        lib_head = "\n".join(lib_rs.read_text(encoding="utf-8").splitlines()[:120])
        has_forbid = (
            "#![forbid(unsafe_code)]" in lib_head
            or '#![cfg_attr(not(target_arch = "wasm32"), forbid(unsafe_code))]' in lib_head
            or '#![cfg_attr(not(feature = "wasm"), forbid(unsafe_code))]' in lib_head
        )
        if not has_forbid:
            issues.append("src/lib.rs:1: missing #![forbid(unsafe_code)] crate root attribute")
        if "allow(unsafe_code)" in lib_head:
            issues.append("src/lib.rs: forbidden allow(unsafe_code) attribute")

    rs_files = sorted(SRC_DIR.rglob("*.rs"))
    prod_files = 0
    prod_loc = 0
    test_loc = 0

    unsafe_re = re.compile(r"\bunsafe\b")
    unwrap_re = re.compile(r"\.unwrap\s*\(\s*\)")
    expect_re = re.compile(r"\.expect\s*\(")
    self_expect_re = re.compile(r"\bself\.expect\s*\(")
    custom_expect_def_re = re.compile(r"\bfn\s+expect\s*\(\s*&mut\s+self\b")
    panic_re = re.compile(r"\b(panic|todo|unimplemented)!\s*\(")

    for path in rs_files:
        rel = path.relative_to(ROOT).as_posix()
        text = path.read_text(encoding="utf-8")
        issues.extend(scan_ai_traces(rel, text))

        rel_parts = path.relative_to(SRC_DIR).parts
        if path.name == "tests.rs" or "internal_tests" in rel_parts:
            _, t_loc, _ = strip_comments_and_split_tests(text)
            test_loc += t_loc
            continue

        prod_files += 1
        p_loc, t_loc, prod_lines = strip_comments_and_split_tests(text)
        prod_loc += p_loc
        test_loc += t_loc

        defines_custom_expect = bool(custom_expect_def_re.search(text))

        for lineno, cl in prod_lines:
            if unsafe_re.search(cl):
                issues.append(f"{rel}:{lineno}: forbidden `unsafe` in production code")
            if unwrap_re.search(cl):
                issues.append(f"{rel}:{lineno}: forbidden `.unwrap()` in production code")
            if expect_re.search(cl):
                stripped = self_expect_re.sub("", cl) if defines_custom_expect else cl
                if expect_re.search(stripped):
                    issues.append(f"{rel}:{lineno}: forbidden `.expect(` in production code")
            m_panic = panic_re.search(cl)
            if m_panic:
                issues.append(
                    f"{rel}:{lineno}: forbidden `{m_panic.group(1)}!(` in production code"
                )

    return prod_files, prod_loc, test_loc, issues


def collect_doc_and_script_paths() -> list[pathlib.Path]:
    paths: list[pathlib.Path] = []
    for name in (
        "README.md",
        "README.ko.md",
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "PROVENANCE.md",
        "THIRD_PARTY.md",
    ):
        p = ROOT / name
        if p.is_file():
            paths.append(p)
    docs_dir = ROOT / "docs"
    if docs_dir.is_dir():
        paths.extend(sorted(docs_dir.glob("*.md")))
        specs_dir = docs_dir / "specs"
        if specs_dir.is_dir():
            paths.extend(sorted(specs_dir.glob("*.md")))
    scripts_dir = ROOT / "scripts"
    if scripts_dir.is_dir():
        for p in sorted(scripts_dir.iterdir()):
            if p.is_file() and p.name != "hygiene_audit.py":
                paths.append(p)
    return paths


def audit_docs_and_scripts() -> list[str]:
    issues: list[str] = []
    for path in collect_doc_and_script_paths():
        rel = path.relative_to(ROOT).as_posix()
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        issues.extend(scan_ai_traces(rel, text))
        issues.extend(scan_commercial_brands(rel, text))
    return issues


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run hygiene, safety, brand/AI-trace, and tracked corpus integrity checks for hwp2x."
    )
    parser.add_argument(
        "--verify-corpus",
        action="store_true",
        help="Verify fixtures/samples/MANIFEST.sha256.tsv only and exit.",
    )
    parser.add_argument(
        "--skip-code-checks",
        action="store_true",
        help="Skip Rust production code safety checks (run corpus + docs/scripts checks only).",
    )
    parser.add_argument(
        "--max-report",
        type=int,
        default=60,
        help="Maximum number of individual violations to print (default: 60).",
    )
    args = parser.parse_args()

    verified_count, total_bytes, corpus_issues = verify_corpus_manifest()

    if args.verify_corpus:
        if corpus_issues:
            sys.stderr.write(f"CORPUS VERIFY FAILED ({len(corpus_issues)} issues):\n")
            for item in corpus_issues[: args.max_report]:
                sys.stderr.write(f"  - {item}\n")
            return 1
        print(
            f"CORPUS_VERIFY=PASS fixtures={verified_count} total_bytes={total_bytes} "
            f"manifest={MANIFEST_PATH.relative_to(ROOT).as_posix()} violations=0"
        )
        return 0

    all_issues: list[str] = []
    all_issues.extend(corpus_issues)

    prod_files = 0
    prod_loc = 0
    test_loc = 0
    if not args.skip_code_checks:
        prod_files, prod_loc, test_loc, code_issues = audit_code_safety()
        all_issues.extend(code_issues)

    doc_issues = audit_docs_and_scripts()
    all_issues.extend(doc_issues)

    if all_issues:
        sys.stderr.write(f"HYGIENE AUDIT FAILED ({len(all_issues)} issues):\n")
        for item in all_issues[: args.max_report]:
            sys.stderr.write(f"  - {item}\n")
        if len(all_issues) > args.max_report:
            sys.stderr.write(f"  ... and {len(all_issues) - args.max_report} more\n")
        return 1

    print(
        f"HYGIENE_AUDIT=PASS prod_files={prod_files} prod_loc={prod_loc} test_loc={test_loc} "
        f"fixtures={verified_count} corpus_bytes={total_bytes} violations=0"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
