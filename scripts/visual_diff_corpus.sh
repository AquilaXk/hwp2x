#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
HWP2X_BIN="${HWP2X_BIN:-$TARGET_DIR/release/hwp2x}"
CORPUS_DIR="${1:-${HWP2X_CORPUS_DIR:-$ROOT/fixtures/samples/valid}}"
OUT_DIR="${2:-$ROOT/target/visual-regression/artifacts}"
MALFORMED_DIR="${HWP2X_MALFORMED_DIR:-$ROOT/fixtures/samples/malformed}"
REPORT_PATH="${REPORT_PATH:-$ROOT/target/visual-regression/visual_parity_report.json}"
DPI="${DPI:-96}"
THRESHOLD="${THRESHOLD:-2.0}"
PDF_RT_THRESHOLD="${PDF_RT_THRESHOLD:-2.5}"

if [[ ! -x "$HWP2X_BIN" ]]; then
  echo "Release binary not found at $HWP2X_BIN; building..."
  (cd "$ROOT" && cargo build --release --bin hwp2x)
fi

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/our" "$OUT_DIR/diff" "$OUT_DIR/pdf" "$(dirname "$REPORT_PATH")"

echo "=== hwp2x Tracked Corpus Visual & Fail-Closed Regression Suite ==="
echo "Binary    : $HWP2X_BIN"
echo "Corpus    : $CORPUS_DIR"
echo "Malformed : $MALFORMED_DIR"
echo "Report    : $REPORT_PATH"
echo "DPI       : $DPI | Pass threshold: <= ${THRESHOLD}% mismatch"
echo ""

python3 - "$HWP2X_BIN" "$CORPUS_DIR" "$MALFORMED_DIR" "$OUT_DIR" "$REPORT_PATH" "$DPI" "$THRESHOLD" "$PDF_RT_THRESHOLD" <<'PYEOF'
import glob
import json
import os
import subprocess
import sys

hwp2x, corpus_dir, malformed_dir, out_dir, report_path, dpi, threshold, pdf_rt_threshold = sys.argv[1:9]
threshold_f = float(threshold)
pdf_rt_threshold_f = float(pdf_rt_threshold)
overall_ok = True


def run_diff(img_a: str, img_b: str, diff_out: str, thresh: float | None = None):
    limit = threshold_f if thresh is None else thresh
    proc = subprocess.run(
        [hwp2x, "render-diff", img_a, img_b, "--threshold", str(limit), "--diff-out", diff_out],
        capture_output=True,
        text=True,
    )
    if not proc.stdout.strip():
        raise RuntimeError(f"render-diff produced empty output (rc={proc.returncode}): {proc.stderr}")
    data = json.loads(proc.stdout)
    return data["report"], bool(data["passed"])


def export_png(src: str, dest_dir: str, page: int | None = 0):
    os.makedirs(dest_dir, exist_ok=True)
    for f in glob.glob(os.path.join(dest_dir, "*.png")):
        os.remove(f)
    cmd = [hwp2x, "export-png", src, "-o", dest_dir, "--dpi", str(dpi)]
    if page is not None:
        cmd.extend(["-p", str(page)])
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    pngs = sorted(glob.glob(os.path.join(dest_dir, "*.png")))
    if not pngs:
        raise RuntimeError(f"export-png emitted zero PNGs for {src}")
    return pngs


# 1. Tracked HWP5 <-> HWPX Cross-Format Visual Parity
print("--- [1/4] Tracked HWP5 <-> HWPX Cross-Format Visual Parity (Page 0) ---")
pair_results = []
if not os.path.isdir(corpus_dir):
    print(f"FAIL: corpus directory not found: {corpus_dir}", file=sys.stderr)
    sys.exit(1)

by_stem: dict[str, set[str]] = {}
for root_d, _, files in os.walk(corpus_dir):
    for fname in files:
        stem_only, ext = os.path.splitext(fname)
        ext_l = ext.lower()
        if ext_l in (".hwp", ".hwpx") and not stem_only.startswith("encrypted_"):
            rel_stem = os.path.relpath(os.path.join(root_d, stem_only), corpus_dir)
            by_stem.setdefault(rel_stem, set()).add(ext_l)

pairs = sorted(k for k, v in by_stem.items() if ".hwp" in v and ".hwpx" in v)
if not pairs:
    print(f"FAIL: no HWP5/HWPX pairs found in {corpus_dir}", file=sys.stderr)
    sys.exit(1)

for idx, stem in enumerate(pairs):
    hwp_path = os.path.join(corpus_dir, stem + ".hwp")
    hwpx_path = os.path.join(corpus_dir, stem + ".hwpx")
    p_hwp = export_png(hwp_path, os.path.join(out_dir, "our", f"pair_{idx}_hwp"), page=0)[0]
    p_hwpx = export_png(hwpx_path, os.path.join(out_dir, "our", f"pair_{idx}_hwpx"), page=0)[0]
    rep, ok = run_diff(p_hwp, p_hwpx, os.path.join(out_dir, "diff", f"pair_{idx:02d}.png"))
    status = "PASS" if ok else "FAIL"
    if not ok:
        overall_ok = False
    pair_results.append({
        "stem": stem,
        "mismatch_percent": rep["mismatch_percent"],
        "ssim_approx": rep["ssim_approx"],
        "mae": rep["mae"],
        "passed": ok,
    })
    print(
        f"  [{status}] {stem:<28} mismatch={rep['mismatch_percent']:6.3f}%  "
        f"SSIM={rep['ssim_approx']:.4f}  MAE={rep['mae']:.3f}"
    )

# 2. PDF Round-Trip Parity
print("\n--- [2/4] Tracked PDF Round-Trip Visual Parity ---")
pdf_roundtrip_results = []
sample_hwp = os.path.join(corpus_dir, "sample_demo.hwp")
for rt_name in ("distribution_viewtext.hwp", "legacy_johab.hwp"):
    rt_src = os.path.join(corpus_dir, rt_name)
    if not os.path.isfile(rt_src):
        print(f"  [FAIL] Missing required tracked fixture: {rt_src}", file=sys.stderr)
        overall_ok = False
        continue
    tag = os.path.splitext(rt_name)[0]
    rt_pdf = os.path.join(out_dir, "pdf", f"{tag}_rt.pdf")
    reimported_hwpx = os.path.join(out_dir, "pdf", f"{tag}_reimported.hwpx")
    subprocess.run([hwp2x, "export-pdf", rt_src, "-o", rt_pdf], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(
        [hwp2x, "import-pdf", rt_pdf, "-o", reimported_hwpx, "--profile", "fidelity"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    p_orig = export_png(rt_src, os.path.join(out_dir, "our", f"pdf_rt_{tag}_orig"), page=0)[0]
    p_re = export_png(reimported_hwpx, os.path.join(out_dir, "our", f"pdf_rt_{tag}_re"), page=0)[0]
    rep_pdf, ok_pdf = run_diff(
        p_orig,
        p_re,
        os.path.join(out_dir, "diff", f"pdf_roundtrip_{tag}.png"),
        thresh=pdf_rt_threshold_f,
    )
    if not ok_pdf:
        overall_ok = False
    pdf_roundtrip_results.append({
        "case": f"{rt_name} -> PDF -> HWPX (fidelity)",
        "mismatch_percent": rep_pdf["mismatch_percent"],
        "ssim_approx": rep_pdf["ssim_approx"],
        "mae": rep_pdf["mae"],
        "passed": ok_pdf,
    })
    print(
        f"  [{'PASS' if ok_pdf else 'FAIL'}] {rt_name:<28} -> PDF -> HWPX  "
        f"mismatch={rep_pdf['mismatch_percent']:6.3f}%  SSIM={rep_pdf['ssim_approx']:.4f}  MAE={rep_pdf['mae']:.3f}"
    )

ruled_pdf = os.path.join(corpus_dir, "ruled_table_doc.pdf")
if not os.path.isfile(ruled_pdf):
    print(f"  [FAIL] Missing required tracked fixture: {ruled_pdf}", file=sys.stderr)
    overall_ok = False
else:
    for profile in ("editable", "fidelity"):
        out_hwpx = os.path.join(out_dir, "pdf", f"ruled_table_{profile}.hwpx")
        imp_proc = subprocess.run(
            [hwp2x, "import-pdf", ruled_pdf, "-o", out_hwpx, "--profile", profile],
            check=True,
            capture_output=True,
            text=True,
        )
        imp_meta = json.loads(imp_proc.stdout)
        pngs = export_png(out_hwpx, os.path.join(out_dir, "our", f"ruled_table_{profile}"), page=0)
        ok_imp = (
            len(pngs) >= 1
            and os.path.getsize(pngs[0]) > 0
            and imp_meta["stats"]["detected_tables"] >= 1
        )
        if not ok_imp:
            overall_ok = False
        pdf_roundtrip_results.append({
            "case": f"ruled_table_doc.pdf -> HWPX ({profile})",
            "pages_rendered": len(pngs),
            "detected_tables": imp_meta["stats"]["detected_tables"],
            "passed": ok_imp,
        })
        print(
            f"  [{'PASS' if ok_imp else 'FAIL'}] ruled_table_doc.pdf import ({profile}) -> "
            f"tables={imp_meta['stats']['detected_tables']} rendered PNG"
        )

# 3. Byte-Identical Deterministic PDF Check (cmp -s)
print("\n--- [3/4] Byte-Identical Deterministic PDF Export (cmp -s) ---")
pdf_a = os.path.join(out_dir, "pdf", "det_a.pdf")
pdf_b = os.path.join(out_dir, "pdf", "det_b.pdf")
subprocess.run([hwp2x, "export-pdf", sample_hwp, "-o", pdf_a], check=True, stdout=subprocess.DEVNULL)
subprocess.run([hwp2x, "export-pdf", sample_hwp, "-o", pdf_b], check=True, stdout=subprocess.DEVNULL)
cmp_rc = subprocess.run(["cmp", "-s", pdf_a, pdf_b]).returncode
det_ok = cmp_rc == 0 and os.path.getsize(pdf_a) > 0
if not det_ok:
    overall_ok = False
print(f"  [{'PASS' if det_ok else 'FAIL'}] deterministic PDF export byte-identical ({os.path.getsize(pdf_a)} bytes)")

# 4. Fail-Closed Malformed Fixture Checks
print("\n--- [4/4] Fail-Closed Malformed Corpus Checks ---")
malformed_results = []
if not os.path.isdir(malformed_dir):
    print(f"FAIL: malformed directory not found: {malformed_dir}", file=sys.stderr)
    overall_ok = False
else:
    malformed_files = sorted(
        os.path.join(malformed_dir, f)
        for f in os.listdir(malformed_dir)
        if os.path.isfile(os.path.join(malformed_dir, f))
    )
    if not malformed_files:
        print(f"FAIL: no malformed fixtures found in {malformed_dir}", file=sys.stderr)
        overall_ok = False
    for mpath in malformed_files:
        mname = os.path.basename(mpath)
        if mname.endswith(".pdf"):
            tmp_out = os.path.join(out_dir, "pdf", f"malformed_{mname}.hwpx")
            cmd = [hwp2x, "import-pdf", mpath, "-o", tmp_out]
        else:
            cmd = [hwp2x, "info", mpath]
        proc = subprocess.run(cmd, capture_output=True, text=True)
        panicked = "panicked at" in proc.stderr or proc.returncode < 0
        passed = proc.returncode != 0 and not panicked
        if not passed:
            overall_ok = False
        malformed_results.append({
            "file": mname,
            "exit_code": proc.returncode,
            "panicked": panicked,
            "passed": passed,
        })
        print(f"  [{'PASS' if passed else 'FAIL'}] {mname:<28} exit_code={proc.returncode} panicked={panicked}")

report = {
    "status": "PASS" if overall_ok else "FAIL",
    "dpi": int(dpi),
    "threshold_percent": threshold_f,
    "hwp5_hwpx_pairs": pair_results,
    "pdf_roundtrip": pdf_roundtrip_results,
    "deterministic_pdf": {
        "source": "sample_demo.hwp",
        "bytes": os.path.getsize(pdf_a),
        "byte_identical": det_ok,
    },
    "malformed_checks": malformed_results,
}

with open(report_path, "w", encoding="utf-8") as fh:
    json.dump(report, fh, indent=2)
    fh.write("\n")

print(f"\nWrote visual parity report: {report_path}")
print(f"OVERALL_STATUS={'PASS' if overall_ok else 'FAIL'}")
sys.exit(0 if overall_ok else 1)
PYEOF
