#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HWP2X_BIN="${HWP2X_BIN:-$ROOT/target/release/hwp2x}"
CORPUS_DIR="${1:-${HWP2X_CORPUS_DIR:-./samples}}"
OUT_DIR="${2:-/tmp/hwp2x-visual-diff}"
DPI="${DPI:-96}"
THRESHOLD="${THRESHOLD:-2.0}"

if [[ ! -x "$HWP2X_BIN" ]]; then
  echo "Release binary not found at $HWP2X_BIN; building..."
  (cd "$ROOT" && cargo build --release --bin hwp2x)
fi

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/ref" "$OUT_DIR/our" "$OUT_DIR/diff"

echo "=== hwp2x Black-Box Visual Pixel-Diff Suite ==="
echo "Binary   : $HWP2X_BIN"
echo "Corpus   : $CORPUS_DIR"
echo "Output   : $OUT_DIR"
echo "DPI      : $DPI | Pass threshold: <= ${THRESHOLD}% mismatch"
echo ""

python3 - "$HWP2X_BIN" "$CORPUS_DIR" "$OUT_DIR" "$DPI" "$THRESHOLD" <<'PYEOF'
import glob
import json
import os
import shutil
import subprocess
import sys

hwp2x, corpus, out_dir, dpi, threshold = sys.argv[1:6]
threshold_f = float(threshold)
has_pdftoppm = shutil.which("pdftoppm") is not None

def run_diff(img_a, img_b, diff_out):
    proc = subprocess.run(
        [hwp2x, "render-diff", img_a, img_b, "--threshold", str(threshold_f), "--diff-out", diff_out],
        capture_output=True,
        text=True,
    )
    data = json.loads(proc.stdout)
    return data["report"], data["passed"]

def export_png(src, dest_dir, page=None):
    os.makedirs(dest_dir, exist_ok=True)
    for f in glob.glob(os.path.join(dest_dir, "*.png")):
        os.remove(f)
    cmd = [hwp2x, "export-png", src, "-o", dest_dir, "--dpi", str(dpi)]
    if page is not None:
        cmd.extend(["-p", str(page)])
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return sorted(glob.glob(os.path.join(dest_dir, "*.png")))

# 1. Real Hancom Viewer Reference PDF Oracle Pairs
print("--- [1/3] Real Hancom Viewer Reference PDF Oracle Pairs ---")
if not has_pdftoppm:
    print("  [SKIP] pdftoppm not found on PATH; install poppler-utils to enable PDF oracle checks.")
elif os.path.isdir(os.path.join(corpus, "hml")):
    hml_dir = os.path.join(corpus, "hml")
    pdf_cases = [
        ("exambank_math_equations_min.hwp", "exambank_math_equations_min-2024.pdf", True),
        ("exambank_math_equations_min.hwpx", "exambank_math_equations_min-2024.pdf", True),
        ("exambank_math_equations_min.hml", "exambank_math_equations_min-2024.pdf", True),
        ("formatting_table.hml", "formatting-table-hancom-viewer-macos.pdf", True),
        ("aligns.hml", "aligns-hancom-viewer-macos.pdf", False),
    ]
    print(f"{'Document vs Hancom PDF':<46} {'Pages':>7} {'Mismatch%':>10} {'SSIM':>8} {'MAE':>7} {'Status':>7}")
    print("-" * 92)
    for doc_name, pdf_name, first_only in pdf_cases:
        doc_path = os.path.join(hml_dir, doc_name)
        pdf_path = os.path.join(hml_dir, pdf_name)
        if not (os.path.isfile(doc_path) and os.path.isfile(pdf_path)):
            continue
        tag = doc_name.replace(".", "_")
        ref_d = os.path.join(out_dir, "ref", tag)
        our_d = os.path.join(out_dir, "our", tag)
        os.makedirs(ref_d, exist_ok=True)
        ppm_cmd = ["pdftoppm", "-png", "-r", str(dpi)]
        if first_only:
            ppm_cmd.extend(["-f", "1", "-l", "1"])
        ppm_cmd.extend([pdf_path, os.path.join(ref_d, "p")])
        subprocess.run(ppm_cmd, check=True)
        ref_pngs = sorted(glob.glob(os.path.join(ref_d, "*.png")))
        our_pngs = export_png(doc_path, our_d, page=0 if first_only else None)
        n = min(len(ref_pngs), len(our_pngs))
        mms, ssims, maes = [], [], []
        for i in range(n):
            rep, _ = run_diff(ref_pngs[i], our_pngs[i], os.path.join(out_dir, "diff", f"{tag}_p{i+1:02d}.png"))
            mms.append(rep["mismatch_percent"])
            ssims.append(rep["ssim_approx"])
            maes.append(rep["mae"])
        avg_mm = sum(mms) / n
        avg_ssim = sum(ssims) / n
        avg_mae = sum(maes) / n
        status = "PASS" if avg_mm <= threshold_f else "OVER"
        print(f"{doc_name:<46} {len(our_pngs):>3}/{len(ref_pngs):<3} {avg_mm:9.3f}% {avg_ssim:8.4f} {avg_mae:7.3f} {status:>7}")
else:
    print(f"  [SKIP] Corpus directory {corpus}/hml not found.")

# 2. Real Hancom HWP5 <-> HWPX Cross-Format Visual Parity
print("\n--- [2/3] Real Hancom HWP5 <-> HWPX Cross-Format Visual Parity (Page 0) ---")
if os.path.isdir(corpus):
    by_stem = {}
    for root, _, files in os.walk(corpus):
        for f in files:
            ext = os.path.splitext(f)[1].lower()
            if ext in (".hwp", ".hwpx"):
                stem = os.path.relpath(os.path.join(root, os.path.splitext(f)[0]), corpus)
                by_stem.setdefault(stem, set()).add(ext)
    pairs = sorted(k for k, v in by_stem.items() if ".hwp" in v and ".hwpx" in v)
    passed = 0
    total_mm = 0.0
    total_ssim = 0.0
    over = []
    for idx, stem in enumerate(pairs):
        p1 = export_png(os.path.join(corpus, stem + ".hwp"), os.path.join(out_dir, "our", f"pair_{idx}_a"), page=0)[0]
        p2 = export_png(os.path.join(corpus, stem + ".hwpx"), os.path.join(out_dir, "our", f"pair_{idx}_b"), page=0)[0]
        rep, ok = run_diff(p1, p2, os.path.join(out_dir, "diff", f"pair_{idx:02d}.png"))
        total_mm += rep["mismatch_percent"]
        total_ssim += rep["ssim_approx"]
        if ok:
            passed += 1
        else:
            over.append((stem, rep["mismatch_percent"], rep["ssim_approx"], rep["mae"]))
    if pairs:
        print(f"Total pairs : {len(pairs)} | Passed (<= {threshold_f:.1f}%): {passed}/{len(pairs)}")
        print(f"Avg mismatch: {total_mm / len(pairs):.3f}% | Avg SSIM: {total_ssim / len(pairs):.4f}")
        if over:
            print("Pairs exceeding threshold:")
            for stem, mm, ssim, mae in over:
                print(f"  [OVER] {stem:<48} mismatch={mm:6.3f}%  SSIM={ssim:.4f}  MAE={mae:.3f}")

# 3. Clean-Room Self Round-Trip Parity (HWP5 <-> HWPX and PDF -> HWPX)
print("\n--- [3/3] Clean-Room Self Round-Trip Visual Parity ---")
sample_hwp = os.path.join(out_dir, "sample.hwp")
sample_hwpx = os.path.join(out_dir, "sample.hwpx")
sample_pdf = os.path.join(out_dir, "sample.pdf")
reimported_hwpx = os.path.join(out_dir, "reimported.hwpx")
subprocess.run([hwp2x, "init-sample", "-o", sample_hwp], check=True, stdout=subprocess.DEVNULL)
subprocess.run([hwp2x, "convert", sample_hwp, "-o", sample_hwpx], check=True, stdout=subprocess.DEVNULL)
subprocess.run([hwp2x, "export-pdf", sample_hwp, "-o", sample_pdf], check=True, stdout=subprocess.DEVNULL)
subprocess.run([hwp2x, "import-pdf", sample_pdf, "-o", reimported_hwpx, "--profile", "fidelity"], check=True, stdout=subprocess.DEVNULL)

p_hwp = export_png(sample_hwp, os.path.join(out_dir, "our", "self_hwp"), page=0)[0]
p_hwpx = export_png(sample_hwpx, os.path.join(out_dir, "our", "self_hwpx"), page=0)[0]
p_pdf_re = export_png(reimported_hwpx, os.path.join(out_dir, "our", "self_pdf_re"), page=0)[0]

rep_rt, ok_rt = run_diff(p_hwp, p_hwpx, os.path.join(out_dir, "diff", "self_hwp_vs_hwpx.png"))
print(f"  Self HWP5 <-> HWPX round-trip : mismatch={rep_rt['mismatch_percent']:6.3f}%  SSIM={rep_rt['ssim_approx']:.4f}  MAE={rep_rt['mae']:.3f}  ({'PASS' if ok_rt else 'OVER'})")
rep_pdf, ok_pdf = run_diff(p_hwp, p_pdf_re, os.path.join(out_dir, "diff", "self_hwp_vs_pdf_reimport.png"))
print(f"  Self HWP5 -> PDF -> HWPX      : mismatch={rep_pdf['mismatch_percent']:6.3f}%  SSIM={rep_pdf['ssim_approx']:.4f}  MAE={rep_pdf['mae']:.3f}  ({'PASS' if ok_pdf else 'OVER'})")
PYEOF
