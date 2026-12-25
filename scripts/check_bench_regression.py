#!/usr/bin/env python3
"""Deterministic release benchmark baseline & tight regression ratchet for hwp2x.

Performs 1 warm-up run followed by N measured runs of `hwp2x bench` per fixture,
takes the per-stage median across runs, and enforces a strict `<= 2.0x` ceiling
against `docs/bench-baseline.json` (with a small sub-millisecond jitter floor so
microsecond-scale cached operations remain deterministic on shared CI runners).
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import statistics
import subprocess
import sys
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parent.parent
BASELINE_PATH = ROOT / "docs" / "bench-baseline.json"

DEFAULT_FIXTURES = [
    "fixtures/samples/valid/multipage_report.hwp",
    "fixtures/samples/valid/sample_demo.hwpx",
    "fixtures/samples/external/hwplib_table.hwp",
    "fixtures/samples/external/hwpxlib_simple_table.hwpx",
]

# Tracked metric keys extracted in microseconds from `hwp2x bench` JSON output.
STAGES: list[tuple[str, str, float]] = [
    ("parse_us", "Parse", 250.0),
    ("layout_cold_us", "Layout (Cold)", 250.0),
    ("layout_cached_us", "Layout (Cached)", 250.0),
    ("query_linear_us", "Query (Linear)", 250.0),
    ("query_indexed_us", "Query (Indexed)", 250.0),
    ("export_svg_us", "Export SVG (Page 0)", 250.0),
    ("export_png_us", "Export PNG 96dpi (Page 0)", 1000.0),
    ("export_pdf_us", "Export PDF (Full)", 500.0),
]


def resolve_binary(cli_bin: str | None) -> pathlib.Path:
    if cli_bin:
        p = pathlib.Path(cli_bin)
        if not p.is_file():
            raise FileNotFoundError(f"hwp2x binary not found: {p}")
        return p
    target_dir = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target")))
    candidate = target_dir / "release" / "hwp2x"
    if candidate.is_file():
        return candidate
    fallback = ROOT / "target" / "release" / "hwp2x"
    if fallback.is_file():
        return fallback
    raise FileNotFoundError(
        f"release hwp2x binary not found at {candidate} or {fallback}; "
        "build with `cargo build --release --bin hwp2x`"
    )


def extract_stage_us(raw: dict[str, Any]) -> dict[str, float]:
    return {
        "parse_us": float(raw["parse"]["avgUs"]),
        "layout_cold_us": float(raw["layout"]["coldAvgMs"]) * 1000.0,
        "layout_cached_us": float(raw["layout"]["cachedAvgMs"]) * 1000.0,
        "query_linear_us": float(raw["query"]["linearAvgUs"]),
        "query_indexed_us": float(raw["query"]["indexedAvgUs"]),
        "export_svg_us": float(raw["export"]["svg"]["avgMs"]) * 1000.0,
        "export_png_us": float(raw["export"]["png96dpi"]["avgMs"]) * 1000.0,
        "export_pdf_us": float(raw["export"]["pdf"]["avgMs"]) * 1000.0,
    }


def run_single_bench(binary: pathlib.Path, fixture: pathlib.Path, iterations: int) -> dict[str, Any]:
    proc = subprocess.run(
        [str(binary), "bench", str(fixture), "--iterations", str(iterations)],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(proc.stdout)


def measure_fixture(
    binary: pathlib.Path,
    rel_fixture: str,
    iterations: int,
    runs: int,
    warmup: int,
) -> dict[str, Any]:
    fixture = ROOT / rel_fixture
    if not fixture.is_file():
        raise FileNotFoundError(f"benchmark fixture missing: {rel_fixture}")

    for _ in range(warmup):
        run_single_bench(binary, fixture, max(1, iterations // 2))

    samples: list[dict[str, float]] = []
    meta_bytes = 0
    meta_pages = 0
    for _ in range(runs):
        raw = run_single_bench(binary, fixture, iterations)
        meta_bytes = int(raw["fileBytes"])
        meta_pages = int(raw["pages"])
        samples.append(extract_stage_us(raw))

    medians = {
        key: round(statistics.median(s[key] for s in samples), 2)
        for key, _, _ in STAGES
    }
    return {
        "file_bytes": meta_bytes,
        "pages": meta_pages,
        "medians_us": medians,
    }


def detect_platform_key(override: str | None = None) -> str:
    if override:
        return override
    if sys.platform == "darwin":
        return "macos"
    if sys.platform.startswith("linux"):
        return "linux"
    return sys.platform


def write_summary_markdown(
    summary_path: pathlib.Path,
    measured: dict[str, Any],
    baseline_fixtures: dict[str, Any] | None,
    max_ratio: float,
    platform_key: str,
) -> None:
    lines = [
        f"## hwp2x Release Benchmark Regression Ratchet (`{platform_key}`)",
        "",
        f"- **Threshold**: median-of-N `<= {max_ratio:.2f}x` baseline (with sub-ms noise floor)",
        "",
        "| Fixture | Stage | Current (µs) | Baseline (µs) | Ratio | Gate |",
        "| :--- | :--- | ---: | ---: | ---: | :---: |",
    ]
    for rel_fixture, entry in measured.items():
        base_entry = (baseline_fixtures or {}).get(rel_fixture, {})
        base_meds = base_entry.get("medians_us", {})
        for key, label, floor_us in STAGES:
            cur_v = entry["medians_us"][key]
            base_v = base_meds.get(key)
            if base_v is not None:
                budget = max(base_v * max_ratio, base_v + floor_us)
                ratio = cur_v / max(base_v, 1.0)
                ok = cur_v <= budget
                gate = "PASS" if ok else "FAIL"
                lines.append(
                    f"| `{pathlib.Path(rel_fixture).name}` | {label} | {cur_v:.1f} | {base_v:.1f} | {ratio:.2f}x | {gate} |"
                )
            else:
                lines.append(
                    f"| `{pathlib.Path(rel_fixture).name}` | {label} | {cur_v:.1f} | — | — | NEW |"
                )
    summary_path.parent.mkdir(parents=True, exist_ok=True)
    with summary_path.open("a", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")


def main() -> int:
    parser = argparse.ArgumentParser(description="Benchmark baseline & <=2.0x regression ratchet.")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--update", action="store_true", help="Regenerate docs/bench-baseline.json")
    mode.add_argument("--check", action="store_true", help="Verify current release perf <= max_ratio")
    parser.add_argument("--bin", dest="binary", help="Path to release hwp2x binary")
    parser.add_argument("--iterations", type=int, default=10, help="Iterations per bench call (default: 10)")
    parser.add_argument("--runs", type=int, default=5, help="Measured runs for median (default: 5)")
    parser.add_argument("--warmup", type=int, default=1, help="Warm-up runs before timing (default: 1)")
    parser.add_argument("--max-ratio", type=float, default=2.0, help="Max allowed regression ratio (default: 2.0)")
    parser.add_argument("--baseline", default=str(BASELINE_PATH), help="Baseline JSON path")
    parser.add_argument("--platform", help="Override platform profile key (default: auto-detect macos/linux)")
    parser.add_argument("--summary-out", help="Optional Markdown file (e.g. $GITHUB_STEP_SUMMARY) to append")
    args = parser.parse_args()

    platform_key = detect_platform_key(args.platform)
    binary = resolve_binary(args.binary)
    baseline_path = pathlib.Path(args.baseline)

    fixtures = list(DEFAULT_FIXTURES)
    existing_baseline: dict[str, Any] | None = None
    baseline_fixtures: dict[str, Any] = {}
    if args.check:
        if not baseline_path.is_file():
            sys.stderr.write(f"FAIL: missing benchmark baseline {baseline_path}\n")
            return 1
        existing_baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
        platforms = existing_baseline.get("platforms")
        if isinstance(platforms, dict):
            if platform_key not in platforms:
                sys.stderr.write(
                    f"FAIL: missing platform profile '{platform_key}' in {baseline_path}\n"
                )
                return 1
            baseline_fixtures = platforms[platform_key].get("fixtures", {})
        else:
            baseline_fixtures = existing_baseline.get("fixtures", {})
        fixtures = list(baseline_fixtures.keys())
        if not fixtures:
            sys.stderr.write(f"FAIL: empty fixture list in {baseline_path}\n")
            return 1

    measured: dict[str, Any] = {}
    for rel_fixture in fixtures:
        measured[rel_fixture] = measure_fixture(
            binary, rel_fixture, args.iterations, args.runs, args.warmup
        )

    if args.update:
        existing_platforms: dict[str, Any] = {}
        if baseline_path.is_file():
            prev = json.loads(baseline_path.read_text(encoding="utf-8"))
            if isinstance(prev.get("platforms"), dict):
                existing_platforms = dict(prev["platforms"])
        existing_platforms[platform_key] = {"fixtures": measured}
        payload = {
            "schema_version": 2,
            "methodology": "release build, warm-up + median-of-N via `hwp2x bench`",
            "max_regression_ratio": args.max_ratio,
            "iterations": args.iterations,
            "runs": args.runs,
            "warmup": args.warmup,
            "stage_noise_floors_us": {k: floor for k, _, floor in STAGES},
            "platforms": existing_platforms,
        }
        baseline_path.parent.mkdir(parents=True, exist_ok=True)
        baseline_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"UPDATED: {baseline_path.relative_to(ROOT)} (platform={platform_key}, {len(measured)} fixtures)")
        for rel_fixture, entry in measured.items():
            m = entry["medians_us"]
            print(
                f"  {rel_fixture:<48} parse={m['parse_us']:7.1f}us "
                f"layout={m['layout_cold_us']:7.1f}us png={m['export_png_us']:7.1f}us pdf={m['export_pdf_us']:7.1f}us"
            )
        return 0

    assert existing_baseline is not None
    max_ratio = float(args.max_ratio)
    floors = existing_baseline.get("stage_noise_floors_us", {})
    failures: list[str] = []

    print(
        f"=== hwp2x Benchmark Regression Ratchet (platform={platform_key}, max_ratio={max_ratio:.2f}x, runs={args.runs}) ==="
    )
    for rel_fixture, entry in measured.items():
        base_meds = baseline_fixtures[rel_fixture]["medians_us"]
        for key, label, default_floor in STAGES:
            cur_v = entry["medians_us"][key]
            base_v = float(base_meds[key])
            floor_us = float(floors.get(key, default_floor))
            budget = max(base_v * max_ratio, base_v + floor_us)
            ratio = cur_v / max(base_v, 1.0)
            ok = cur_v <= budget
            tag = "PASS" if ok else "FAIL"
            print(
                f"  [{tag}] {pathlib.Path(rel_fixture).name:<28} {label:<26} "
                f"cur={cur_v:8.1f}us  base={base_v:8.1f}us  ratio={ratio:5.2f}x  budget={budget:8.1f}us"
            )
            if not ok:
                failures.append(
                    f"{rel_fixture}::{key}: {cur_v:.1f}us > budget {budget:.1f}us "
                    f"(baseline={base_v:.1f}us, ratio={ratio:.2f}x > {max_ratio:.2f}x)"
                )

    if args.summary_out:
        write_summary_markdown(
            pathlib.Path(args.summary_out), measured, baseline_fixtures, max_ratio, platform_key
        )

    if failures:
        sys.stderr.write(f"\nBENCH_RATCHET=FAIL platform={platform_key} ({len(failures)} regressions):\n")
        for f in failures:
            sys.stderr.write(f"  - {f}\n")
        return 1

    print(
        f"\nBENCH_RATCHET=PASS platform={platform_key} fixtures={len(measured)} "
        f"stages={len(measured) * len(STAGES)} regressions=0"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
