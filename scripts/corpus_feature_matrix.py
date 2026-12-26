#!/usr/bin/env python3
"""Generate and enforce the hwp2x Feature x Sample coverage matrix.

Inspects every tracked fixture in `fixtures/samples/MANIFEST.sha256.tsv` using
the compiled `hwp2x` CLI (never mock data) and verifies non-vacuous positive
coverage across all required format, provenance, structural, and fail-closed
feature dimensions.
"""

from __future__ import annotations

import argparse
import difflib
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import zipfile
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORPUS_DIR = ROOT / "fixtures" / "samples"
MANIFEST_PATH = CORPUS_DIR / "MANIFEST.sha256.tsv"
MATRIX_PATH = ROOT / "docs" / "CORPUS_FEATURE_MATRIX.md"

FEATURE_COLUMNS: list[tuple[str, str]] = [
    ("hwp5", "HWP 5.0"),
    ("hwp3", "HWP 3.x"),
    ("hwpx", "HWPX"),
    ("hml", "HML"),
    ("pdf", "PDF"),
    ("external", "External"),
    ("cjk", "CJK"),
    ("tables", "Tables"),
    ("equations", "Equations"),
    ("headers_footers", "Hdr/Ftr"),
    ("multipage", "Multi-Pg"),
    ("shapes_charts", "Shapes/Charts"),
    ("encrypted", "Encrypted"),
    ("viewtext", "ViewText"),
    ("fail_closed", "Fail-Closed"),
]

# Non-vacuous positive minimum fixture counts per feature column.
REQUIRED_MINIMUMS: dict[str, int] = {
    "hwp5": 28,
    "hwp3": 1,
    "hwpx": 30,
    "hml": 2,
    "pdf": 1,
    "external": 40,
    "cjk": 24,
    "tables": 15,
    "equations": 6,
    "headers_footers": 7,
    "multipage": 10,
    "shapes_charts": 20,
    "encrypted": 2,
    "viewtext": 2,
    "fail_closed": 6,
}


def resolve_binary(cli_bin: str | None) -> pathlib.Path:
    if cli_bin:
        p = pathlib.Path(cli_bin)
        if not p.is_file():
            raise FileNotFoundError(f"hwp2x binary not found: {p}")
        return p
    target_dir = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target")))
    for profile in ("release", "debug"):
        for base in (target_dir, ROOT / "target"):
            candidate = base / profile / "hwp2x"
            if candidate.is_file():
                return candidate
    raise FileNotFoundError("hwp2x binary not found; build with `cargo build --release --bin hwp2x`")


def load_manifest() -> list[dict[str, str]]:
    lines = MANIFEST_PATH.read_text(encoding="utf-8").splitlines()
    if not lines:
        raise RuntimeError("empty MANIFEST.sha256.tsv")
    rows: list[dict[str, str]] = []
    for line in lines[1:]:
        if not line.strip():
            continue
        rel_path, size_bytes, sha256, source, lic, category = line.split("\t")
        rows.append(
            {
                "rel_path": rel_path,
                "size_bytes": size_bytes,
                "sha256": sha256,
                "source": source,
                "license": lic,
                "category": category,
            }
        )
    return rows


def has_cjk(text: str) -> bool:
    return any(
        (0xAC00 <= ord(ch) <= 0xD7A3)
        or (0x3130 <= ord(ch) <= 0x318F)
        or (0x4E00 <= ord(ch) <= 0x9FFF)
        for ch in text
    )


def inspect_fixture(binary: pathlib.Path, row: dict[str, str], tmp_dir: pathlib.Path) -> dict[str, Any]:
    rel = row["rel_path"]
    cat = row["category"]
    full = CORPUS_DIR / rel
    raw = full.read_bytes()
    feats: dict[str, bool] = {k: False for k, _ in FEATURE_COLUMNS}

    if rel.startswith("external/"):
        feats["external"] = True

    if cat == "adversarial":
        if rel.endswith(".pdf"):
            out_hwpx = tmp_dir / f"malformed_{pathlib.Path(rel).stem}.hwpx"
            proc = subprocess.run(
                [str(binary), "import-pdf", str(full), "-o", str(out_hwpx)],
                capture_output=True,
                text=True,
            )
        else:
            proc = subprocess.run(
                [str(binary), "info", str(full)],
                capture_output=True,
                text=True,
            )
        panicked = "panicked at" in proc.stderr or proc.returncode < 0
        feats["fail_closed"] = proc.returncode != 0 and not panicked
        return {
            "rel_path": rel,
            "category": cat,
            "license": row["license"],
            "provenance": "Synthetic (adversarial)",
            "pages": 0,
            "features": feats,
        }

    if cat in ("hwp5", "hwp3", "hwpx", "hml", "pdf"):
        feats[cat] = True

    if "encrypted_" in rel:
        feats["encrypted"] = True
        proc = subprocess.run([str(binary), "info", str(full)], capture_output=True, text=True)
        if proc.returncode == 0:
            raise RuntimeError(f"encrypted fixture {rel} unexpectedly succeeded without password")
        return {
            "rel_path": rel,
            "category": cat,
            "license": row["license"],
            "provenance": "Synthetic" if not feats["external"] else "External",
            "pages": 0,
            "features": feats,
        }

    if cat == "pdf":
        out_hwpx = tmp_dir / f"pdf_{pathlib.Path(rel).stem}.hwpx"
        proc = subprocess.run(
            [str(binary), "import-pdf", str(full), "-o", str(out_hwpx), "--profile", "editable"],
            capture_output=True,
            text=True,
            check=True,
        )
        imp = json.loads(proc.stdout)
        stats = imp.get("stats", {})
        feats["tables"] = int(stats.get("detected_tables", 0)) >= 1
        pages = int(stats.get("imported_pages", 0))
        feats["multipage"] = pages > 1
        txt_proc = subprocess.run(
            [str(binary), "to-markdown", str(out_hwpx)],
            capture_output=True,
            text=True,
            check=True,
        )
        feats["cjk"] = has_cjk(txt_proc.stdout)
        return {
            "rel_path": rel,
            "category": cat,
            "license": row["license"],
            "provenance": "Synthetic" if not feats["external"] else "External",
            "pages": pages,
            "features": feats,
        }

    # Check ViewText distribution marker in HWP 5.0 CFB stream directory bytes.
    if cat == "hwp5" and b"V\x00i\x00e\x00w\x00T\x00e\x00x\x00t" in raw:
        feats["viewtext"] = True

    # Inspect structured metadata via `hwp2x info` and `hwp2x dump-ir`.
    info_proc = subprocess.run(
        [str(binary), "info", str(full)],
        capture_output=True,
        text=True,
        check=True,
    )
    info = json.loads(info_proc.stdout)
    pages = int(info.get("pages", info.get("pageCount", 1)))
    feats["multipage"] = pages > 1
    feats["tables"] = int(info.get("tables", info.get("tableCount", 0))) > 0

    ir_proc = subprocess.run(
        [str(binary), "dump", str(full)],
        capture_output=True,
        text=True,
        check=True,
    )
    ir = json.loads(ir_proc.stdout)
    ir_text_parts: list[str] = []
    for sec in ir.get("sections", []):
        if sec.get("headers") or sec.get("footers"):
            feats["headers_footers"] = True
        for para in sec.get("paragraphs", []):
            for run in para.get("runs", []):
                txt = run.get("text")
                if isinstance(txt, str) and txt:
                    ir_text_parts.append(txt)
                ctrl = run.get("control")
                if isinstance(ctrl, dict):
                    if "Table" in ctrl:
                        feats["tables"] = True
                    if "Equation" in ctrl:
                        feats["equations"] = True
                    if "Shape" in ctrl or "Chart" in ctrl or "Picture" in ctrl or "TextBox" in ctrl:
                        feats["shapes_charts"] = True

    if not feats["equations"] and cat == "hwpx":
        with zipfile.ZipFile(full, "r") as zf:
            for name in zf.namelist():
                if name.endswith(".xml"):
                    blob = zf.read(name).decode("utf-8", errors="ignore")
                    if "<hp:equation" in blob or ":equation" in blob:
                        feats["equations"] = True
                    if "<hp:header" in blob or "<hp:footer" in blob:
                        feats["headers_footers"] = True
                    if "<hp:tbl" in blob:
                        feats["tables"] = True

    txt_proc = subprocess.run(
        [str(binary), "to-markdown", str(full)],
        capture_output=True,
        text=True,
        check=True,
    )
    all_text = txt_proc.stdout + "\n" + "".join(ir_text_parts)
    feats["cjk"] = has_cjk(all_text)

    # Also double-check actual page count via `export-svg` count for accuracy.
    svg_dir = tmp_dir / f"svg_{rel.replace('/', '_')}"
    svg_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [str(binary), "export-svg", str(full), "-o", str(svg_dir)],
        capture_output=True,
        text=True,
        check=True,
    )
    svg_pages = len(list(svg_dir.glob("page_*.svg")))
    if svg_pages > 0:
        pages = svg_pages
        feats["multipage"] = pages > 1

    return {
        "rel_path": rel,
        "category": cat,
        "license": row["license"],
        "provenance": "External" if feats["external"] else "Synthetic",
        "pages": pages,
        "features": feats,
    }


def render_matrix_markdown(results: list[dict[str, Any]], totals: dict[str, int]) -> str:
    lines = [
        "# `hwp2x` Corpus Feature × Sample Coverage Matrix",
        "",
        "Generated deterministically by `scripts/corpus_feature_matrix.py` from `fixtures/samples/MANIFEST.sha256.tsv` using the live `hwp2x` CLI (`info`, `dump`, `to-markdown`, `export-svg`, `import-pdf`). Do not edit manually.",
        "",
        "## Feature Coverage Gate Summary",
        "",
        "| Feature Dimension | Covered Samples | Minimum Gate | Status |",
        "| :--- | ---: | ---: | :---: |",
    ]
    for key, label in FEATURE_COLUMNS:
        cov = totals[key]
        req = REQUIRED_MINIMUMS[key]
        status = "PASS" if cov >= req else "FAIL"
        lines.append(f"| {label} (`{key}`) | {cov} | >= {req} | **{status}** |")

    lines.extend(
        [
            "",
            f"Total tracked fixtures: **{len(results)}** "
            f"(External permissive: **{totals['external']}**, "
            f"Synthetic valid: **{sum(1 for r in results if not r['features']['external'] and not r['features']['fail_closed'])}**, "
            f"Malformed fail-closed: **{totals['fail_closed']}**).",
            "",
            "## Per-Sample Feature Matrix",
            "",
        ]
    )

    header = "| Fixture | Origin | Pages | " + " | ".join(lbl for _, lbl in FEATURE_COLUMNS) + " |"
    sep = "| :--- | :--- | ---: | " + " | ".join(":---:" for _ in FEATURE_COLUMNS) + " |"
    lines.append(header)
    lines.append(sep)
    for r in results:
        marks = " | ".join("Y" if r["features"][k] else "·" for k, _ in FEATURE_COLUMNS)
        lines.append(
            f"| `{r['rel_path']}` | {r['provenance']} | {r['pages']} | {marks} |"
        )
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate or verify Feature x Sample corpus matrix.")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--update", action="store_true", help="Regenerate docs/CORPUS_FEATURE_MATRIX.md")
    mode.add_argument("--check", action="store_true", help="Verify matrix freshness and positive feature gates")
    parser.add_argument("--bin", dest="binary", help="Path to hwp2x binary")
    args = parser.parse_args()

    binary = resolve_binary(args.binary)
    rows = load_manifest()

    with tempfile.TemporaryDirectory(prefix="hwp2x_matrix_") as td:
        tmp_dir = pathlib.Path(td)
        results = [inspect_fixture(binary, row, tmp_dir) for row in rows]

    totals = {
        key: sum(1 for r in results if r["features"][key])
        for key, _ in FEATURE_COLUMNS
    }
    rendered = render_matrix_markdown(results, totals)

    gate_failures = [
        f"feature '{key}' covered by {totals[key]} samples (< required {REQUIRED_MINIMUMS[key]})"
        for key, _ in FEATURE_COLUMNS
        if totals[key] < REQUIRED_MINIMUMS[key]
    ]
    if gate_failures:
        sys.stderr.write("FAIL: corpus feature matrix positive gates failed:\n")
        for g in gate_failures:
            sys.stderr.write(f"  - {g}\n")
        return 1

    if args.update:
        MATRIX_PATH.parent.mkdir(parents=True, exist_ok=True)
        MATRIX_PATH.write_text(rendered, encoding="utf-8")
        print(
            f"UPDATED: {MATRIX_PATH.relative_to(ROOT)} "
            f"(fixtures={len(results)}, external={totals['external']}, all_gates=PASS)"
        )
        return 0

    if not MATRIX_PATH.is_file():
        sys.stderr.write(f"FAIL: missing {MATRIX_PATH.relative_to(ROOT)}; run --update\n")
        return 1

    existing = MATRIX_PATH.read_text(encoding="utf-8")
    if existing != rendered:
        diff = difflib.unified_diff(
            existing.splitlines(keepends=True),
            rendered.splitlines(keepends=True),
            fromfile=str(MATRIX_PATH.relative_to(ROOT)),
            tofile="generated-CORPUS_FEATURE_MATRIX.md",
        )
        sys.stderr.write("FAIL: docs/CORPUS_FEATURE_MATRIX.md is out of date:\n")
        sys.stderr.writelines(diff)
        return 1

    print(
        f"FEATURE_MATRIX=PASS fixtures={len(results)} external={totals['external']} "
        f"dimensions={len(FEATURE_COLUMNS)} violations=0"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
