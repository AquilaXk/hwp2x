#!/usr/bin/env python3
"""Independent reference visual parity & per-document/per-page quality ratchet for hwp2x.

Evaluates five visual verification suites at 96 DPI (stdlib Python 3 only), with the
vast majority of checks driven by independent external reference engines (Poppler
`pdftoppm`/`pdftotext` and headless `soffice`):
  1. hwp5_hwpx_pairs: all pages of tracked HWP 5.0 <-> HWPX fixture pairs (self-check).
  2. pdf_rasterizer_cross_check: direct `hwp2x export-png` vs independent Poppler
     `pdftoppm` rasterization of `hwp2x export-pdf --text-as-paths` across ALL valid
     synthetic targets AND ALL tracked external Apache-2.0 HWP 5.0 / HWPX fixtures.
  3. office_engine_cross_check: native HWP 3.x + ODT/DOCX interop exports + post-edit
     (`hwp2x redact`) exported ODT/DOCX reopen rendered through headless `soffice` ->
     `pdftoppm` + `pdftotext`, verifying page count, text fidelity, edit survival, and
     pixel SSIM / FG accuracy / Ink IoU.
  4. pdf_roundtrip + ruled_table_import + deterministic_pdf (`cmp -s`).
  5. malformed_checks: fail-closed adversarial inputs (non-zero exit, zero panics).

Supports a strict Monotonic Baseline Guard on `--update-baseline` (refuses to lower
existing per-page baselines or drop fixtures unless `--allow-regression --reason "..."`
is explicitly passed).
"""

from __future__ import annotations

import argparse
from concurrent.futures import ProcessPoolExecutor
import json
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORPUS_DIR = ROOT / "fixtures" / "samples"
MANIFEST_PATH = CORPUS_DIR / "MANIFEST.sha256.tsv"
BASELINE_PATH = ROOT / "docs" / "visual-baseline.json"
DEFAULT_REPORT_PATH = ROOT / "target" / "visual-regression" / "visual_parity_report.json"

PNG_SIG = b"\x89PNG\r\n\x1a\n"
INK_LUM_THRESHOLD = 245.0
POST_EDIT_MARKER = "R3VERIFIEDEDIT"

CORE_SYNTHETIC_PDF_XCHECK: list[str] = [
    "valid/sample_demo.hwp",
    "valid/multipage_report.hwp",
    "valid/typography_math.hwp",
    "valid/legacy_johab.hwp",
    "valid/distribution_viewtext.hwp",
    "valid/chart_shape.hwpx",
]

# Independent headless office suite cases (>= 20 diverse synthetic + external + post-edit reopen).
# Tuple: (rel_path, mode) where mode in {"native_hwp3", "odt", "docx", "post_edit_odt", "post_edit_docx"}.
OFFICE_CROSS_CHECK_CASES: list[tuple[str, str]] = [
    ("valid/legacy_johab.hwp", "native_hwp3"),
    ("valid/sample_demo.hwp", "odt"),
    ("valid/sample_demo.hwp", "docx"),
    ("valid/multipage_report.hwp", "odt"),
    ("valid/multipage_report.hwp", "docx"),
    ("valid/typography_math.hwp", "odt"),
    ("valid/typography_math.hwp", "docx"),
    ("valid/distribution_viewtext.hwp", "odt"),
    ("external/hwplib_table.hwp", "odt"),
    ("external/hwplib_table.hwp", "docx"),
    ("external/hwplib_merging_cell.hwp", "odt"),
    ("external/hwplib_merging_cell.hwp", "docx"),
    ("external/hwplib_header_footer.hwp", "odt"),
    ("external/hwplib_footnote_endnote.hwp", "odt"),
    ("external/hwplib_numbering_levels.hwp", "odt"),
    ("external/hwplib_para_head.hwp", "odt"),
    ("external/hwplib_clickhere_field.hwp", "odt"),
    ("external/hwplib_distribution.hwp", "odt"),
    ("external/hwpxlib_simple_table.hwpx", "odt"),
    ("external/hwpxlib_simple_table.hwpx", "docx"),
    ("external/hwpxlib_nested_table.hwpx", "odt"),
    ("external/hwpxlib_highlighted_table.hwpx", "odt"),
    ("external/hwpxlib_multi_column.hwpx", "odt"),
    ("external/hwpxlib_para_head.hwpx", "odt"),
    ("external/hwpxlib_multipara.hwpx", "odt"),
    ("external/hwpxlib_project_plan.hwpx", "odt"),
    # Post-edit external reopen (mutate via `hwp2x redact`, export ODT/DOCX, reopen in soffice)
    ("valid/sample_demo.hwp", "post_edit_odt"),
    ("valid/sample_demo.hwp", "post_edit_docx"),
    ("external/hwplib_table.hwp", "post_edit_odt"),
    ("external/hwpxlib_simple_table.hwpx", "post_edit_docx"),
]


def decode_png_rgba(path: pathlib.Path) -> tuple[int, int, bytearray]:
    """Pure-Python stdlib PNG decoder returning (width, height, rgba_bytes)."""
    raw = path.read_bytes()
    if not raw.startswith(PNG_SIG):
        raise ValueError(f"not a PNG file: {path}")

    pos = 8
    width = height = 0
    bit_depth = color_type = interlace = 0
    palette: list[tuple[int, int, int]] = []
    trns: bytes | None = None
    idat = bytearray()

    while pos + 8 <= len(raw):
        length, ctype = struct.unpack(">I4s", raw[pos : pos + 8])
        pos += 8
        chunk = raw[pos : pos + length]
        pos += length + 4  # skip CRC
        if ctype == b"IHDR":
            width, height, bit_depth, color_type, _, _, interlace = struct.unpack(
                ">IIBBBBB", chunk
            )
            if interlace != 0:
                raise ValueError(f"interlaced PNG unsupported: {path}")
            if bit_depth not in (1, 2, 4, 8, 16):
                raise ValueError(f"unsupported bit depth {bit_depth}: {path}")
        elif ctype == b"PLTE":
            palette = [
                (chunk[i], chunk[i + 1], chunk[i + 2])
                for i in range(0, len(chunk) - 2, 3)
            ]
        elif ctype == b"tRNS":
            trns = chunk
        elif ctype == b"IDAT":
            idat.extend(chunk)
        elif ctype == b"IEND":
            break

    data = zlib.decompress(bytes(idat))
    channels_map = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
    channels = channels_map[color_type]
    bpp = max(1, (channels * bit_depth + 7) // 8)
    stride = (width * channels * bit_depth + 7) // 8

    recon = bytearray(height * stride)
    in_off = 0
    for y in range(height):
        ftype = data[in_off]
        in_off += 1
        row_start = y * stride
        prev_start = (y - 1) * stride
        if ftype == 0:
            recon[row_start : row_start + stride] = data[in_off : in_off + stride]
        elif ftype == 1:
            for i in range(stride):
                a = recon[row_start + i - bpp] if i >= bpp else 0
                recon[row_start + i] = (data[in_off + i] + a) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                b = recon[prev_start + i] if y > 0 else 0
                recon[row_start + i] = (data[in_off + i] + b) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                a = recon[row_start + i - bpp] if i >= bpp else 0
                b = recon[prev_start + i] if y > 0 else 0
                recon[row_start + i] = (data[in_off + i] + ((a + b) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                a = recon[row_start + i - bpp] if i >= bpp else 0
                b = recon[prev_start + i] if y > 0 else 0
                c = recon[prev_start + i - bpp] if (y > 0 and i >= bpp) else 0
                p = a + b - c
                pa = abs(p - a)
                pb = abs(p - b)
                pc = abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                recon[row_start + i] = (data[in_off + i] + pr) & 0xFF
        else:
            raise ValueError(f"unknown PNG filter {ftype} in {path}")
        in_off += stride

    rgba = bytearray(width * height * 4)
    if color_type == 6 and bit_depth == 8:
        rgba[:] = recon
        return width, height, rgba
    if color_type == 2 and bit_depth == 8:
        out_i = 0
        for i in range(0, len(recon), 3):
            rgba[out_i] = recon[i]
            rgba[out_i + 1] = recon[i + 1]
            rgba[out_i + 2] = recon[i + 2]
            rgba[out_i + 3] = 255
            out_i += 4
        return width, height, rgba
    if color_type == 0 and bit_depth == 8:
        out_i = 0
        for g in recon:
            rgba[out_i] = g
            rgba[out_i + 1] = g
            rgba[out_i + 2] = g
            rgba[out_i + 3] = 255
            out_i += 4
        return width, height, rgba
    if color_type == 4 and bit_depth == 8:
        out_i = 0
        for i in range(0, len(recon), 2):
            g = recon[i]
            rgba[out_i] = g
            rgba[out_i + 1] = g
            rgba[out_i + 2] = g
            rgba[out_i + 3] = recon[i + 1]
            out_i += 4
        return width, height, rgba
    if color_type == 3 and bit_depth == 8:
        out_i = 0
        for idx in recon:
            r, g, b = palette[idx]
            a = trns[idx] if (trns is not None and idx < len(trns)) else 255
            rgba[out_i] = r
            rgba[out_i + 1] = g
            rgba[out_i + 2] = b
            rgba[out_i + 3] = a
            out_i += 4
        return width, height, rgba
    if bit_depth == 16 and color_type in (0, 2, 4, 6):
        out_i = 0
        step = channels * 2
        for i in range(0, len(recon), step):
            if color_type == 6:
                r, g, b, a = recon[i], recon[i + 2], recon[i + 4], recon[i + 6]
            elif color_type == 2:
                r, g, b, a = recon[i], recon[i + 2], recon[i + 4], 255
            elif color_type == 4:
                r = g = b = recon[i]
                a = recon[i + 2]
            else:
                r = g = b = recon[i]
                a = 255
            rgba[out_i : out_i + 4] = bytes((r, g, b, a))
            out_i += 4
        return width, height, rgba

    raise ValueError(f"unsupported PNG format color_type={color_type} bit_depth={bit_depth}: {path}")


def compute_image_metrics(path_a: pathlib.Path, path_b: pathlib.Path) -> dict[str, Any]:
    """Compute exact mismatch %, 8x8 SSIM, MAE, foreground F1 accuracy, and Ink IoU."""
    wa, ha, pa = decode_png_rgba(path_a)
    wb, hb, pb = decode_png_rgba(path_b)
    w = max(wa, wb)
    h = max(ha, hb)
    total = w * h
    if total == 0:
        return {
            "width": 0,
            "height": 0,
            "width_a": wa,
            "height_a": ha,
            "width_b": wb,
            "height_b": hb,
            "dim_match": wa == wb and ha == hb,
            "is_blank": True,
            "mismatch_percent": 0.0,
            "exact_0lsb_pct": 100.0,
            "fg_exact_0lsb_pct": None,
            "within16_pct": 100.0,
            "ssim": 1.0,
            "mae": 0.0,
            "fg_accuracy": 1.0,
            "ink_iou": 1.0,
            "ink_pixels_a": 0,
            "ink_pixels_b": 0,
        }

    lum_a = [255.0] * total
    lum_b = [255.0] * total
    mismatched = 0
    exact_0lsb = 0
    within16 = 0
    fg_exact_0lsb = 0
    abs_err_sum = 0
    tp = fp = fn = 0
    ink_a = ink_b = 0

    for y in range(h):
        row_off = y * w
        a_in_y = y < ha
        b_in_y = y < hb
        a_row = y * wa * 4
        b_row = y * wb * 4
        for x in range(w):
            if a_in_y and x < wa:
                ia = a_row + x * 4
                ra, ga, ba, aa = pa[ia], pa[ia + 1], pa[ia + 2], pa[ia + 3]
                if aa < 255:
                    inv = 255 - aa
                    ra = (ra * aa + 255 * inv) // 255
                    ga = (ga * aa + 255 * inv) // 255
                    ba = (ba * aa + 255 * inv) // 255
            else:
                ra = ga = ba = 255

            if b_in_y and x < wb:
                ib = b_row + x * 4
                rb, gb, bb, ab = pb[ib], pb[ib + 1], pb[ib + 2], pb[ib + 3]
                if ab < 255:
                    inv = 255 - ab
                    rb = (rb * ab + 255 * inv) // 255
                    gb = (gb * ab + 255 * inv) // 255
                    bb = (bb * ab + 255 * inv) // 255
            else:
                rb = gb = bb = 255

            dr = abs(ra - rb)
            dg = abs(ga - gb)
            db = abs(ba - bb)
            is_exact = dr == 0 and dg == 0 and db == 0
            if is_exact:
                exact_0lsb += 1
            if dr <= 16 and dg <= 16 and db <= 16:
                within16 += 1
            if dr > 4 or dg > 4 or db > 4:
                mismatched += 1
            abs_err_sum += dr + dg + db

            la = 0.299 * ra + 0.587 * ga + 0.114 * ba
            lb = 0.299 * rb + 0.587 * gb + 0.114 * bb
            idx = row_off + x
            lum_a[idx] = la
            lum_b[idx] = lb

            fa = la < INK_LUM_THRESHOLD
            fb = lb < INK_LUM_THRESHOLD
            if fa:
                ink_a += 1
            if fb:
                ink_b += 1
            if fa or fb:
                if is_exact:
                    fg_exact_0lsb += 1
            if fa and fb:
                tp += 1
            elif fa and not fb:
                fp += 1
            elif fb and not fa:
                fn += 1

    c1 = (0.01 * 255.0) ** 2
    c2 = (0.03 * 255.0) ** 2
    ssim_sum = 0.0
    blocks = 0
    for by in range(0, h, 8):
        bh = min(8, h - by)
        for bx in range(0, w, 8):
            bw = min(8, w - bx)
            n = bw * bh
            sa = sb = 0.0
            for dy in range(bh):
                base = (by + dy) * w + bx
                for dx in range(bw):
                    sa += lum_a[base + dx]
                    sb += lum_b[base + dx]
            ma = sa / n
            mb = sb / n
            va = vb = cov = 0.0
            for dy in range(bh):
                base = (by + dy) * w + bx
                for dx in range(bw):
                    da = lum_a[base + dx] - ma
                    db_ = lum_b[base + dx] - mb
                    va += da * da
                    vb += db_ * db_
                    cov += da * db_
            va /= n
            vb /= n
            cov /= n
            num = (2.0 * ma * mb + c1) * (2.0 * cov + c2)
            den = (ma * ma + mb * mb + c1) * (va + vb + c2)
            ssim_sum += num / den if den > 0.0 else 1.0
            blocks += 1

    ssim = ssim_sum / max(blocks, 1)
    union = tp + fp + fn
    is_blank = ink_a == 0 and ink_b == 0
    ink_iou = 1.0 if union == 0 else (tp / union)
    fg_denom = 2 * tp + fp + fn
    fg_accuracy = 1.0 if fg_denom == 0 else ((2 * tp) / fg_denom)
    fg_exact_0lsb_pct = None if union == 0 else round(fg_exact_0lsb * 100.0 / union, 4)

    return {
        "width": w,
        "height": h,
        "width_a": wa,
        "height_a": ha,
        "width_b": wb,
        "height_b": hb,
        "dim_match": wa == wb and ha == hb,
        "is_blank": is_blank,
        "mismatch_percent": round(mismatched * 100.0 / total, 4),
        "exact_0lsb_pct": round(exact_0lsb * 100.0 / total, 4),
        "fg_exact_0lsb_pct": fg_exact_0lsb_pct,
        "within16_pct": round(within16 * 100.0 / total, 4),
        "ssim": round(ssim, 5),
        "mae": round(abs_err_sum / (total * 3.0), 4),
        "fg_accuracy": round(fg_accuracy, 5),
        "ink_iou": round(ink_iou, 5),
        "ink_pixels_a": ink_a,
        "ink_pixels_b": ink_b,
    }


def _compute_metrics_worker(args: tuple[str, str, int]) -> tuple[int, dict[str, Any]]:
    pa, pb, page_idx = args
    m = compute_image_metrics(pathlib.Path(pa), pathlib.Path(pb))
    m["page"] = page_idx
    return page_idx, m


def resolve_binary(cli_bin: str | None) -> pathlib.Path:
    if cli_bin:
        p = pathlib.Path(cli_bin)
        if not p.is_file():
            raise FileNotFoundError(f"hwp2x binary not found: {p}")
        return p
    target_dir = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target")))
    for base in (target_dir, ROOT / "target"):
        candidate = base / "release" / "hwp2x"
        if candidate.is_file():
            return candidate
    raise FileNotFoundError(
        "release hwp2x binary not found; build with `cargo build --release --bin hwp2x`"
    )


def load_external_manifest_paths() -> list[str]:
    if not MANIFEST_PATH.is_file():
        return []
    out: list[str] = []
    for line in MANIFEST_PATH.read_text(encoding="utf-8").splitlines()[1:]:
        if not line.strip():
            continue
        rel = line.split("\t")[0]
        if rel.startswith("external/"):
            out.append(rel)
    return sorted(out)


def export_hwp2x_pngs(
    binary: pathlib.Path, src: pathlib.Path, dest_dir: pathlib.Path, dpi: int
) -> list[pathlib.Path]:
    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [str(binary), "export-png", str(src), "-o", str(dest_dir), "--dpi", str(dpi)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    pngs = sorted(dest_dir.glob("page_*.png"))
    if not pngs:
        raise RuntimeError(f"export-png produced 0 pages for {src}")
    return pngs


def rasterize_pdf_pdftoppm(
    pdftoppm: str, pdf_path: pathlib.Path, dest_dir: pathlib.Path, dpi: int
) -> list[pathlib.Path]:
    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)
    prefix = dest_dir / "page"
    subprocess.run(
        [pdftoppm, "-png", "-r", str(dpi), str(pdf_path), str(prefix)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    pngs = sorted(dest_dir.glob("page-*.png"))
    if not pngs:
        raise RuntimeError(f"pdftoppm produced 0 PNGs for {pdf_path}")
    return pngs


_WORD_RE = re.compile(r"[A-Za-z0-9\uAC00-\uD7A3\u3130-\u318F\u4E00-\u9FFF]+")


def extract_word_tokens(text: str) -> list[str]:
    return [m.group(0).lower() for m in _WORD_RE.finditer(text)]


def compute_text_recall(ref_text: str, office_text: str) -> tuple[float, int, int]:
    """Fraction of alphanumeric/CJK tokens in `ref_text` that appear in `office_text`."""
    ref_tokens = extract_word_tokens(ref_text)
    off_norm = "".join(extract_word_tokens(office_text))
    if not ref_tokens:
        return 1.0, 0, len(off_norm)
    matched = sum(1 for tok in ref_tokens if tok in off_norm)
    return round(matched / len(ref_tokens), 4), len(ref_tokens), len(off_norm)


def pick_redact_target_token(markdown_text: str) -> str:
    """Deterministically pick a meaningful >=2-char token for post-edit redact tests."""
    for m in _WORD_RE.finditer(markdown_text):
        tok = m.group(0)
        if len(tok) >= 2 and not tok.isdigit():
            return tok
    for m in _WORD_RE.finditer(markdown_text):
        return m.group(0)
    raise RuntimeError("no non-empty word token available for post-edit redaction")


def extract_pdftotext(pdftotext_bin: str | None, pdf_path: pathlib.Path) -> str:
    if not pdftotext_bin:
        return ""
    proc = subprocess.run(
        [pdftotext_bin, str(pdf_path), "-"],
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout


def evaluate_all(
    binary: pathlib.Path,
    dpi: int,
    out_dir: pathlib.Path,
    pdftoppm: str | None,
    pdftotext_bin: str | None,
    soffice: str | None,
) -> dict[str, Any]:
    out_dir.mkdir(parents=True, exist_ok=True)
    workers = max(1, min(4, os.cpu_count() or 2))

    # 1. Tracked HWP5 <-> HWPX Cross-Format Pairs (ALL pages)
    print(f"--- [1/5] Tracked HWP5 <-> HWPX Cross-Format Parity (All Pages @ {dpi} DPI) ---")
    pair_stems = ["multipage_report", "sample_demo", "typography_math"]
    hwp5_hwpx_pairs: dict[str, Any] = {}
    with ProcessPoolExecutor(max_workers=workers) as pool:
        for stem in pair_stems:
            hwp_p = CORPUS_DIR / "valid" / f"{stem}.hwp"
            hwpx_p = CORPUS_DIR / "valid" / f"{stem}.hwpx"
            pngs_hwp = export_hwp2x_pngs(binary, hwp_p, out_dir / "pairs" / f"{stem}_hwp", dpi)
            pngs_hwpx = export_hwp2x_pngs(binary, hwpx_p, out_dir / "pairs" / f"{stem}_hwpx", dpi)
            jobs = [(str(pa), str(pb), i) for i, (pa, pb) in enumerate(zip(pngs_hwp, pngs_hwpx))]
            page_metrics = [m for _, m in sorted(pool.map(_compute_metrics_worker, jobs))]
            for m in page_metrics:
                fg0_str = (
                    "BLANK"
                    if m["is_blank"]
                    else f"{m['fg_exact_0lsb_pct']:6.2f}%"
                )
                print(
                    f"  {stem} p{m['page']}: mismatch={m['mismatch_percent']:6.3f}%  "
                    f"exact0={m['exact_0lsb_pct']:6.2f}%  fg0={fg0_str}  "
                    f"SSIM={m['ssim']:.5f}  FG={m['fg_accuracy']:.4f}  IoU={m['ink_iou']:.4f}  MAE={m['mae']:.3f}"
                )
            hwp5_hwpx_pairs[stem] = {
                "hwp_pages": len(pngs_hwp),
                "hwpx_pages": len(pngs_hwpx),
                "page_count_match": len(pngs_hwp) == len(pngs_hwpx),
                "pages": page_metrics,
                "calibrated_on_platform": True,
            }

        # 2. Independent PDF Rasterizer Cross-Check (hwp2x PNG vs export-pdf --text-as-paths -> pdftoppm)
        pdf_cross_check: dict[str, Any] = {}
        if pdftoppm:
            cross_targets = CORE_SYNTHETIC_PDF_XCHECK + load_external_manifest_paths()
            print(
                f"\n--- [2/5] Independent PDF Rasterizer Cross-Check "
                f"({len(cross_targets)} docs, hwp2x PNG vs Poppler pdftoppm @ {dpi} DPI) ---"
            )
            render_jobs: list[tuple[str, list[pathlib.Path], list[pathlib.Path]]] = []
            for rel in cross_targets:
                src = CORPUS_DIR / rel
                tag = rel.replace("/", "_").replace(".", "_")
                direct_pngs = export_hwp2x_pngs(
                    binary, src, out_dir / "pdf_xcheck" / f"{tag}_direct", dpi
                )
                pdf_out = out_dir / "pdf_xcheck" / f"{tag}.pdf"
                pdf_out.parent.mkdir(parents=True, exist_ok=True)
                subprocess.run(
                    [str(binary), "export-pdf", str(src), "-o", str(pdf_out), "--text-as-paths"],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                poppler_pngs = rasterize_pdf_pdftoppm(
                    pdftoppm, pdf_out, out_dir / "pdf_xcheck" / f"{tag}_poppler", dpi
                )
                render_jobs.append((rel, direct_pngs, poppler_pngs))

            flat_jobs: list[tuple[str, str, int]] = []
            slices: list[tuple[str, int, int, int, int]] = []
            for rel, direct_pngs, poppler_pngs in render_jobs:
                start = len(flat_jobs)
                for p_idx, (pa, pb) in enumerate(zip(direct_pngs, poppler_pngs)):
                    flat_jobs.append((str(pa), str(pb), p_idx))
                slices.append((rel, len(direct_pngs), len(poppler_pngs), start, len(flat_jobs)))

            all_metrics = list(pool.map(_compute_metrics_worker, flat_jobs))
            for rel, n_dir, n_pop, s_idx, e_idx in slices:
                page_metrics = [m for _, m in all_metrics[s_idx:e_idx]]
                for m in page_metrics:
                    blank_tag = " [BLANK]" if m["is_blank"] else ""
                    fg0_str = (
                        "  BLANK"
                        if m["is_blank"]
                        else f"{m['fg_exact_0lsb_pct']:6.2f}%"
                    )
                    dim_tag = "" if m["dim_match"] else f" [DIM {m['width_a']}x{m['height_a']}!={m['width_b']}x{m['height_b']}]"
                    print(
                        f"  {rel:<42} p{m['page']}: mismatch={m['mismatch_percent']:6.3f}%  "
                        f"exact0={m['exact_0lsb_pct']:6.2f}%  fg0={fg0_str}  "
                        f"SSIM={m['ssim']:.5f}  FG={m['fg_accuracy']:.4f}  IoU={m['ink_iou']:.4f}  "
                        f"MAE={m['mae']:.3f}{blank_tag}{dim_tag}"
                    )
                pdf_cross_check[rel] = {
                    "direct_pages": n_dir,
                    "poppler_pages": n_pop,
                    "page_count_match": n_dir == n_pop,
                    "pages": page_metrics,
                    "calibrated_on_platform": True,
                }
        else:
            print("\n--- [2/5] Independent PDF Rasterizer Cross-Check (SKIPPED: pdftoppm unavailable) ---")

        # 3. Independent Headless Office Engine Cross-Check (soffice -> pdftoppm + pdftotext)
        office_cross_check: dict[str, Any] = {}
        if soffice and pdftoppm:
            print(
                f"\n--- [3/5] Independent Headless Office Engine Cross-Check "
                f"({len(OFFICE_CROSS_CHECK_CASES)} cases, soffice -> pdftoppm + pdftotext @ {dpi} DPI) ---"
            )
            soffice_profile = out_dir / "soffice_profile"
            soffice_profile.mkdir(parents=True, exist_ok=True)
            batch_in_dir = out_dir / "office_batch_in"
            batch_out_dir = out_dir / "office_batch_out"
            batch_in_dir.mkdir(parents=True, exist_ok=True)
            batch_out_dir.mkdir(parents=True, exist_ok=True)

            prepared: list[dict[str, Any]] = []
            batch_files: list[str] = []
            for idx, (rel, mode) in enumerate(OFFICE_CROSS_CHECK_CASES):
                src = CORPUS_DIR / rel
                case_key = f"{rel}::{mode}"
                case_stem = f"case_{idx:02d}"
                effective_src = src
                edit_target: str | None = None

                if mode.startswith("post_edit_"):
                    fmt = mode.removeprefix("post_edit_")
                    md_orig = subprocess.run(
                        [str(binary), "to-markdown", str(src)],
                        capture_output=True,
                        text=True,
                        check=True,
                    ).stdout
                    edit_target = pick_redact_target_token(md_orig)
                    edited_hwpx = out_dir / "office_edited" / f"{case_stem}_edited.hwpx"
                    edited_hwpx.parent.mkdir(parents=True, exist_ok=True)
                    subprocess.run(
                        [
                            str(binary),
                            "redact",
                            str(src),
                            "--pattern",
                            edit_target,
                            "--replacement",
                            POST_EDIT_MARKER,
                            "-o",
                            str(edited_hwpx),
                        ],
                        check=True,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
                    effective_src = edited_hwpx
                    office_input = batch_in_dir / f"{case_stem}.{fmt}"
                    subprocess.run(
                        [
                            str(binary),
                            "interop-export",
                            str(effective_src),
                            "--format",
                            fmt,
                            "-o",
                            str(office_input),
                        ],
                        check=True,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
                elif mode == "native_hwp3":
                    office_input = batch_in_dir / f"{case_stem}.hwp"
                    shutil.copy2(src, office_input)
                else:
                    office_input = batch_in_dir / f"{case_stem}.{mode}"
                    subprocess.run(
                        [
                            str(binary),
                            "interop-export",
                            str(src),
                            "--format",
                            mode,
                            "-o",
                            str(office_input),
                        ],
                        check=True,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )

                ref_md = subprocess.run(
                    [str(binary), "to-markdown", str(effective_src)],
                    capture_output=True,
                    text=True,
                    check=True,
                ).stdout
                direct_pngs = export_hwp2x_pngs(
                    binary, effective_src, out_dir / "office_xcheck" / f"{case_stem}_direct", dpi
                )
                batch_files.append(str(office_input))
                prepared.append(
                    {
                        "case_key": case_key,
                        "case_stem": case_stem,
                        "mode": mode,
                        "edit_target": edit_target,
                        "ref_md": ref_md,
                        "direct_pngs": direct_pngs,
                    }
                )

            # Single batched headless soffice invocation for all office cases
            subprocess.run(
                [
                    soffice,
                    f"-env:UserInstallation=file://{soffice_profile}",
                    "--headless",
                    "--convert-to",
                    "pdf",
                    "--outdir",
                    str(batch_out_dir),
                    *batch_files,
                ],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )

            office_metric_jobs: list[tuple[str, str, int]] = []
            office_ref_pngs: list[list[pathlib.Path]] = []
            office_texts: list[str] = []
            for item in prepared:
                pdf_p = batch_out_dir / f"{item['case_stem']}.pdf"
                if not pdf_p.is_file():
                    raise RuntimeError(f"soffice produced no PDF for {item['case_key']}: {pdf_p}")
                ref_pngs = rasterize_pdf_pdftoppm(
                    pdftoppm, pdf_p, out_dir / "office_xcheck" / f"{item['case_stem']}_ref", dpi
                )
                office_ref_pngs.append(ref_pngs)
                office_texts.append(extract_pdftotext(pdftotext_bin, pdf_p))
                office_metric_jobs.append((str(item["direct_pngs"][0]), str(ref_pngs[0]), 0))

            office_metrics = [m for _, m in pool.map(_compute_metrics_worker, office_metric_jobs)]
            for item, ref_pngs, off_txt, m0 in zip(
                prepared, office_ref_pngs, office_texts, office_metrics
            ):
                case_key = item["case_key"]
                text_recall, ref_tok_count, off_char_count = compute_text_recall(
                    item["ref_md"], off_txt
                )
                entry: dict[str, Any] = {
                    "direct_pages": len(item["direct_pngs"]),
                    "office_pages": len(ref_pngs),
                    "page_count_match": len(item["direct_pngs"]) == len(ref_pngs),
                    "text_recall": text_recall,
                    "ref_tokens": ref_tok_count,
                    "office_text_chars": off_char_count,
                    "page0": m0,
                    "calibrated_on_platform": True,
                }
                if item["mode"].startswith("post_edit_"):
                    off_compact = re.sub(r"\s+", "", off_txt).upper()
                    entry["edit_marker_found"] = POST_EDIT_MARKER in off_compact
                    entry["edit_target_token"] = item["edit_target"]
                office_cross_check[case_key] = entry
                edit_tag = ""
                if "edit_marker_found" in entry:
                    edit_tag = f"  edit_ok={entry['edit_marker_found']}"
                dim_tag = (
                    ""
                    if m0["dim_match"]
                    else f" [DIM {m0['width_a']}x{m0['height_a']}!={m0['width_b']}x{m0['height_b']}]"
                )
                fg0_str = (
                    "BLANK"
                    if m0["is_blank"]
                    else f"{m0['fg_exact_0lsb_pct']:5.2f}%"
                )
                print(
                    f"  {case_key:<52} pages={entry['direct_pages']}/{entry['office_pages']}  "
                    f"txt={text_recall:.3f}  exact0={m0['exact_0lsb_pct']:6.2f}%  fg0={fg0_str}  "
                    f"SSIM={m0['ssim']:.5f}  FG={m0['fg_accuracy']:.4f}  "
                    f"IoU={m0['ink_iou']:.4f}  ink={m0['ink_pixels_a']}/{m0['ink_pixels_b']}{edit_tag}{dim_tag}"
                )
        else:
            print(
                "\n--- [3/5] Independent Headless Office Engine Cross-Check "
                "(SKIPPED: soffice/pdftoppm unavailable) ---"
            )

    # 4. PDF Round-Trip + Deterministic PDF (cmp -s)
    print("\n--- [4/5] Tracked PDF Round-Trip & Byte-Identical Determinism ---")
    pdf_roundtrip: dict[str, Any] = {}
    for rt_name in ("distribution_viewtext.hwp", "legacy_johab.hwp"):
        rt_src = CORPUS_DIR / "valid" / rt_name
        tag = rt_src.stem
        rt_pdf = out_dir / "pdf_rt" / f"{tag}.pdf"
        rt_hwpx = out_dir / "pdf_rt" / f"{tag}_re.hwpx"
        rt_pdf.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            [str(binary), "export-pdf", str(rt_src), "-o", str(rt_pdf)],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        subprocess.run(
            [str(binary), "import-pdf", str(rt_pdf), "-o", str(rt_hwpx), "--profile", "fidelity"],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        orig_pngs = export_hwp2x_pngs(binary, rt_src, out_dir / "pdf_rt" / f"{tag}_orig", dpi)
        re_pngs = export_hwp2x_pngs(binary, rt_hwpx, out_dir / "pdf_rt" / f"{tag}_re", dpi)
        m = compute_image_metrics(orig_pngs[0], re_pngs[0])
        m["page"] = 0
        m["orig_pages"] = len(orig_pngs)
        m["re_pages"] = len(re_pngs)
        m["page_count_match"] = len(orig_pngs) == len(re_pngs)
        m["calibrated_on_platform"] = True
        pdf_roundtrip[rt_name] = m
        fg0_str = "BLANK" if m["is_blank"] else f"{m['fg_exact_0lsb_pct']:5.2f}%"
        print(
            f"  {rt_name:<30} -> PDF -> HWPX: pages={m['orig_pages']}/{m['re_pages']}  "
            f"mismatch={m['mismatch_percent']:6.3f}%  exact0={m['exact_0lsb_pct']:6.2f}%  "
            f"fg0={fg0_str}  SSIM={m['ssim']:.5f}  FG={m['fg_accuracy']:.4f}  IoU={m['ink_iou']:.4f}"
        )

    ruled_pdf = CORPUS_DIR / "valid" / "ruled_table_doc.pdf"
    ruled_tables: dict[str, Any] = {}
    for prof in ("editable", "fidelity"):
        out_hwpx = out_dir / "pdf_rt" / f"ruled_{prof}.hwpx"
        proc = subprocess.run(
            [str(binary), "import-pdf", str(ruled_pdf), "-o", str(out_hwpx), "--profile", prof],
            check=True,
            capture_output=True,
            text=True,
        )
        imp = json.loads(proc.stdout)
        pngs = export_hwp2x_pngs(binary, out_hwpx, out_dir / "pdf_rt" / f"ruled_{prof}_png", dpi)
        ruled_tables[prof] = {
            "pages_rendered": len(pngs),
            "detected_tables": int(imp["stats"]["detected_tables"]),
            "passed": len(pngs) >= 1 and int(imp["stats"]["detected_tables"]) >= 1,
        }
        print(f"  ruled_table_doc.pdf ({prof:<8}): pages={len(pngs)} tables={imp['stats']['detected_tables']}")

    det_a = out_dir / "pdf_rt" / "det_a.pdf"
    det_b = out_dir / "pdf_rt" / "det_b.pdf"
    sample_hwp = CORPUS_DIR / "valid" / "sample_demo.hwp"
    subprocess.run(
        [str(binary), "export-pdf", str(sample_hwp), "-o", str(det_a), "--text-as-paths"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    subprocess.run(
        [str(binary), "export-pdf", str(sample_hwp), "-o", str(det_b), "--text-as-paths"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    det_ok = det_a.read_bytes() == det_b.read_bytes() and det_a.stat().st_size > 0
    print(f"  deterministic PDF (--text-as-paths): byte_identical={det_ok} ({det_a.stat().st_size} bytes)")

    # 5. Malformed Fail-Closed Checks
    print("\n--- [5/5] Malformed Fail-Closed Suite ---")
    malformed_dir = CORPUS_DIR / "malformed"
    malformed_results = []
    for mpath in sorted(p for p in malformed_dir.iterdir() if p.is_file()):
        if mpath.suffix == ".pdf":
            cmd = [
                str(binary),
                "import-pdf",
                str(mpath),
                "-o",
                str(out_dir / "pdf_rt" / f"mal_{mpath.stem}.hwpx"),
            ]
        else:
            cmd = [str(binary), "info", str(mpath)]
        proc = subprocess.run(cmd, capture_output=True, text=True)
        panicked = "panicked at" in proc.stderr or proc.returncode < 0
        passed = proc.returncode != 0 and not panicked
        malformed_results.append(
            {
                "file": mpath.name,
                "exit_code": proc.returncode,
                "panicked": panicked,
                "passed": passed,
            }
        )
        print(
            f"  [{'PASS' if passed else 'FAIL'}] {mpath.name:<28} exit_code={proc.returncode} panicked={panicked}"
        )

    n_self_pages = sum(len(v["pages"]) for v in hwp5_hwpx_pairs.values()) + len(pdf_roundtrip)
    poppler_pages = [p for v in pdf_cross_check.values() for p in v["pages"]]
    n_poppler_pages = len(poppler_pages)
    poppler_blank = [p for p in poppler_pages if p.get("is_blank")]
    poppler_non_blank = [p for p in poppler_pages if not p.get("is_blank")]
    poppler_dim_mismatches = sum(1 for p in poppler_pages if not p.get("dim_match", True))
    office_pages_p0 = [v["page0"] for v in office_cross_check.values()]
    office_dim_mismatches = sum(1 for p in office_pages_p0 if not p.get("dim_match", True))
    n_office_cases = len(office_cross_check)
    n_ext_checks = n_poppler_pages + n_office_cases
    n_total_visual = n_self_pages + n_ext_checks
    ext_share = round(100.0 * n_ext_checks / max(n_total_visual, 1), 1)

    return {
        "schema_version": 4,
        "dpi": dpi,
        "oracle_summary": {
            "self_comparison_checks": n_self_pages,
            "independent_poppler_docs": len(pdf_cross_check),
            "independent_poppler_pages": n_poppler_pages,
            "poppler_non_blank_pages": len(poppler_non_blank),
            "poppler_blank_pages": len(poppler_blank),
            "poppler_dim_mismatches": poppler_dim_mismatches,
            "poppler_non_blank_exact0_avg": round(
                sum(p["exact_0lsb_pct"] for p in poppler_non_blank) / max(len(poppler_non_blank), 1),
                4,
            )
            if poppler_non_blank
            else None,
            "poppler_non_blank_fg_exact0_avg": round(
                sum(
                    p["fg_exact_0lsb_pct"]
                    for p in poppler_non_blank
                    if p.get("fg_exact_0lsb_pct") is not None
                )
                / max(len(poppler_non_blank), 1),
                4,
            )
            if poppler_non_blank
            else None,
            "independent_office_cases": n_office_cases,
            "office_dim_mismatches": office_dim_mismatches,
            "office_fg_avg": round(
                sum(p["fg_accuracy"] for p in office_pages_p0) / max(len(office_pages_p0), 1), 5
            )
            if office_pages_p0
            else None,
            "office_iou_avg": round(
                sum(p["ink_iou"] for p in office_pages_p0) / max(len(office_pages_p0), 1), 5
            )
            if office_pages_p0
            else None,
            "independent_oracle_total": n_ext_checks,
            "independent_oracle_share_percent": ext_share,
        },
        "hwp5_hwpx_pairs": hwp5_hwpx_pairs,
        "pdf_rasterizer_cross_check": pdf_cross_check,
        "office_engine_cross_check": office_cross_check,
        "pdf_roundtrip": pdf_roundtrip,
        "ruled_table_import": ruled_tables,
        "deterministic_pdf": {
            "source": "valid/sample_demo.hwp",
            "bytes": det_a.stat().st_size,
            "byte_identical": det_ok,
        },
        "malformed_checks": malformed_results,
    }


def detect_platform_key(override: str | None = None) -> str:
    if override:
        return override
    if sys.platform == "darwin":
        return "macos"
    if sys.platform.startswith("linux"):
        return "linux"
    return sys.platform


def check_monotonic_update(
    prev_plat: dict[str, Any], new_plat: dict[str, Any]
) -> list[str]:
    """Monotonic baseline guard: forbid dropping fixtures or lowering existing per-page quality."""
    regressions: list[str] = []

    def check_page_mono(label: str, cur: dict[str, Any], prev: dict[str, Any]) -> None:
        # Transitioning a previously blank (0-ink) page to real rendered ink is an improvement,
        # not a regression against the vacuously 100% blank-page metrics.
        prev_blank = prev.get("ink_pixels_a", 0) == 0 and prev.get("ink_pixels_b", 0) == 0
        cur_has_ink = cur.get("ink_pixels_a", 0) > 0 and cur.get("ink_pixels_b", 0) > 0
        if prev_blank and cur_has_ink:
            return
        if cur["mismatch_percent"] > prev["mismatch_percent"] + 0.05:
            regressions.append(
                f"{label}: mismatch worsened {prev['mismatch_percent']:.4f}% -> {cur['mismatch_percent']:.4f}%"
            )
        if cur["ssim"] < prev["ssim"] - 0.002:
            regressions.append(
                f"{label}: SSIM lowered {prev['ssim']:.5f} -> {cur['ssim']:.5f}"
            )
        if cur["fg_accuracy"] < prev["fg_accuracy"] - 0.005:
            regressions.append(
                f"{label}: FG accuracy lowered {prev['fg_accuracy']:.5f} -> {cur['fg_accuracy']:.5f}"
            )
        if cur["ink_iou"] < prev["ink_iou"] - 0.005:
            regressions.append(
                f"{label}: Ink IoU lowered {prev['ink_iou']:.5f} -> {cur['ink_iou']:.5f}"
            )

    for section in ("hwp5_hwpx_pairs", "pdf_rasterizer_cross_check"):
        prev_sec = prev_plat.get(section, {})
        new_sec = new_plat.get(section, {})
        for key, pdoc in prev_sec.items():
            if key not in new_sec:
                regressions.append(f"{section}.{key}: fixture dropped from baseline")
                continue
            ndoc = new_sec[key]
            if pdoc.get("page_count_match") and not ndoc.get("page_count_match"):
                regressions.append(f"{section}.{key}: page_count_match regressed True -> False")
            for cp, bp in zip(ndoc.get("pages", []), pdoc.get("pages", [])):
                check_page_mono(f"{section}:{key}:p{bp['page']}", cp, bp)

    prev_off = prev_plat.get("office_engine_cross_check", {})
    new_off = new_plat.get("office_engine_cross_check", {})
    for key, pdoc in prev_off.items():
        if key not in new_off:
            regressions.append(f"office_engine_cross_check.{key}: case dropped from baseline")
            continue
        ndoc = new_off[key]
        if pdoc.get("page_count_match") and not ndoc.get("page_count_match"):
            regressions.append(
                f"office_engine_cross_check.{key}: page_count_match regressed True -> False"
            )
        if "text_recall" in pdoc and ndoc.get("text_recall", 1.0) < pdoc["text_recall"] - 0.02:
            regressions.append(
                f"office_engine_cross_check.{key}: text_recall lowered "
                f"{pdoc['text_recall']:.4f} -> {ndoc.get('text_recall', 0.0):.4f}"
            )
        if pdoc.get("page0") and ndoc.get("page0"):
            if ndoc["page0"]["ssim"] < pdoc["page0"]["ssim"] - 0.005:
                regressions.append(
                    f"office_engine_cross_check.{key}: SSIM lowered "
                    f"{pdoc['page0']['ssim']:.5f} -> {ndoc['page0']['ssim']:.5f}"
                )

    prev_rt = prev_plat.get("pdf_roundtrip", {})
    new_rt = new_plat.get("pdf_roundtrip", {})
    for key, pm in prev_rt.items():
        if key not in new_rt:
            regressions.append(f"pdf_roundtrip.{key}: fixture dropped from baseline")
            continue
        check_page_mono(f"pdf_roundtrip:{key}", new_rt[key], pm)

    return regressions


def check_ratchet(
    current: dict[str, Any],
    baseline: dict[str, Any],
    platform_key: str,
    require_pdftoppm: bool,
    require_soffice: bool,
) -> list[str]:
    failures: list[str] = []
    eps = baseline.get("ratchet_epsilons", {})
    eps_mismatch = float(eps.get("mismatch_percent", 0.25))
    eps_ssim = float(eps.get("ssim", 0.005))
    eps_fg = float(eps.get("fg_accuracy", 0.015))
    eps_iou = float(eps.get("ink_iou", 0.015))

    # Wider cross-font transfer epsilons ONLY for provisional entries not yet calibrated on Linux CI.
    prov_eps = baseline.get("provisional_transfer_epsilons", {})
    prov_mm = float(prov_eps.get("mismatch_percent", 4.0))
    prov_ssim = float(prov_eps.get("ssim", 0.03))
    prov_fg = float(prov_eps.get("fg_accuracy", 0.15))
    prov_iou = float(prov_eps.get("ink_iou", 0.20))

    floors = baseline.get("floors", {})
    pair_max_mm = float(floors.get("hwp5_hwpx_max_mismatch_percent", 1.0))
    pair_min_ssim = float(floors.get("hwp5_hwpx_min_ssim", 0.98))
    pdf_x_max_mm = float(floors.get("pdf_rasterizer_max_mismatch_percent", 25.0))
    pdf_x_min_ssim = float(floors.get("pdf_rasterizer_min_ssim", 0.95))
    rt_max_mm = float(floors.get("pdf_roundtrip_max_mismatch_percent", 2.5))
    rt_min_ssim = float(floors.get("pdf_roundtrip_min_ssim", 0.90))
    office_min_ssim = float(floors.get("office_engine_min_ssim", 0.60))
    office_min_text_recall = float(floors.get("office_engine_min_text_recall", 0.90))
    office_native_hwp3_min_text_recall = float(
        floors.get("office_native_hwp3_min_text_recall", 0.60)
    )

    platforms = baseline.get("platforms")
    if isinstance(platforms, dict):
        if platform_key not in platforms:
            return [f"visual-baseline.json missing platform profile '{platform_key}'"]
        plat_base = platforms[platform_key]
    else:
        plat_base = baseline

    def cmp_page(
        label: str,
        cur: dict[str, Any],
        base: dict[str, Any],
        max_mm: float,
        min_ssim: float,
        calibrated: bool = True,
    ) -> None:
        e_mm = eps_mismatch if calibrated else prov_mm
        e_ssim = eps_ssim if calibrated else prov_ssim
        e_fg = eps_fg if calibrated else prov_fg
        e_iou = eps_iou if calibrated else prov_iou

        if cur["mismatch_percent"] > max_mm:
            failures.append(
                f"{label}: mismatch {cur['mismatch_percent']:.4f}% > hard floor {max_mm:.2f}%"
            )
        if cur["ssim"] < min_ssim:
            failures.append(f"{label}: SSIM {cur['ssim']:.5f} < hard floor {min_ssim:.4f}")
        base_blank = base.get("ink_pixels_a", 0) == 0 and base.get("ink_pixels_b", 0) == 0
        cur_has_ink = cur.get("ink_pixels_a", 0) > 0 and cur.get("ink_pixels_b", 0) > 0
        if base_blank and cur_has_ink:
            return
        if cur["mismatch_percent"] > base["mismatch_percent"] + e_mm:
            failures.append(
                f"{label}: mismatch regressed {cur['mismatch_percent']:.4f}% > "
                f"baseline {base['mismatch_percent']:.4f}% + {e_mm}"
            )
        if cur["ssim"] < base["ssim"] - e_ssim:
            failures.append(
                f"{label}: SSIM regressed {cur['ssim']:.5f} < baseline {base['ssim']:.5f} - {e_ssim}"
            )
        if cur["fg_accuracy"] < base["fg_accuracy"] - e_fg:
            failures.append(
                f"{label}: FG accuracy regressed {cur['fg_accuracy']:.5f} < "
                f"baseline {base['fg_accuracy']:.5f} - {e_fg}"
            )
        if cur["ink_iou"] < base["ink_iou"] - e_iou:
            failures.append(
                f"{label}: Ink IoU regressed {cur['ink_iou']:.5f} < "
                f"baseline {base['ink_iou']:.5f} - {e_iou}"
            )

    # 1. HWP5 <-> HWPX pairs (all pages)
    for stem, base_pair in plat_base.get("hwp5_hwpx_pairs", {}).items():
        cur_pair = current["hwp5_hwpx_pairs"].get(stem)
        if not cur_pair:
            failures.append(f"hwp5_hwpx_pairs.{stem}: missing from current run")
            continue
        if not cur_pair["page_count_match"] or cur_pair["hwp_pages"] != base_pair["hwp_pages"]:
            failures.append(
                f"hwp5_hwpx_pairs.{stem}: page count mismatch "
                f"cur=({cur_pair['hwp_pages']},{cur_pair['hwpx_pages']}) vs base={base_pair['hwp_pages']}"
            )
            continue
        for cp, bp in zip(cur_pair["pages"], base_pair["pages"]):
            cmp_page(f"pair:{stem}:p{cp['page']}", cp, bp, pair_max_mm, pair_min_ssim, True)

    # 2. Independent Poppler pdftoppm cross-check
    if require_pdftoppm and not current["pdf_rasterizer_cross_check"]:
        failures.append("pdf_rasterizer_cross_check: pdftoppm required but missing")
    elif current["pdf_rasterizer_cross_check"]:
        for rel, base_doc in plat_base.get("pdf_rasterizer_cross_check", {}).items():
            cur_doc = current["pdf_rasterizer_cross_check"].get(rel)
            if not cur_doc:
                failures.append(f"pdf_rasterizer_cross_check.{rel}: missing from current run")
                continue
            calibrated = bool(base_doc.get("calibrated_on_platform", True))
            if not cur_doc["page_count_match"] or (
                calibrated and cur_doc["direct_pages"] != base_doc["direct_pages"]
            ):
                failures.append(
                    f"pdf_rasterizer_cross_check.{rel}: page count mismatch "
                    f"cur=({cur_doc['direct_pages']},{cur_doc['poppler_pages']}) vs base={base_doc['direct_pages']}"
                )
                continue
            for cp, bp in zip(cur_doc["pages"], base_doc["pages"]):
                cmp_page(
                    f"pdf_xcheck:{rel}:p{cp['page']}",
                    cp,
                    bp,
                    pdf_x_max_mm,
                    pdf_x_min_ssim,
                    calibrated,
                )

    # 3. Independent headless office layout engine (soffice) cross-check
    if require_soffice and not current["office_engine_cross_check"]:
        failures.append("office_engine_cross_check: soffice required but missing")
    elif current["office_engine_cross_check"]:
        for case_key, base_doc in plat_base.get("office_engine_cross_check", {}).items():
            cur_doc = current["office_engine_cross_check"].get(case_key)
            if not cur_doc:
                failures.append(f"office_engine_cross_check.{case_key}: missing from current run")
                continue
            if cur_doc["office_pages"] < 1 or cur_doc["page0"]["ink_pixels_b"] < 100:
                failures.append(
                    f"office_engine_cross_check.{case_key}: empty/blank independent render "
                    f"(pages={cur_doc['office_pages']}, ink={cur_doc['page0']['ink_pixels_b']})"
                )
            calibrated_off = bool(base_doc.get("calibrated_on_platform", True))
            if calibrated_off and base_doc.get("page_count_match") and not cur_doc.get("page_count_match"):
                failures.append(
                    f"office_engine_cross_check.{case_key}: page count mismatch "
                    f"cur={cur_doc['direct_pages']}/{cur_doc['office_pages']}"
                )
            if cur_doc["page0"]["ssim"] < office_min_ssim:
                failures.append(
                    f"office_engine_cross_check.{case_key}: SSIM {cur_doc['page0']['ssim']:.5f} "
                    f"< floor {office_min_ssim:.4f}"
                )
            min_recall = (
                office_native_hwp3_min_text_recall
                if case_key.endswith("::native_hwp3")
                else office_min_text_recall
            )
            if cur_doc.get("ref_tokens", 0) > 0 and cur_doc.get("text_recall", 1.0) < min_recall:
                failures.append(
                    f"office_engine_cross_check.{case_key}: pdftotext recall "
                    f"{cur_doc['text_recall']:.4f} < floor {min_recall:.2f}"
                )
            if case_key.endswith(("::post_edit_odt", "::post_edit_docx")):
                if not cur_doc.get("edit_marker_found", False):
                    failures.append(
                        f"office_engine_cross_check.{case_key}: post-edit marker "
                        f"'{POST_EDIT_MARKER}' missing from soffice pdftotext output"
                    )
            if bool(base_doc.get("calibrated_on_platform", True)):
                base_ssim = float(base_doc["page0"]["ssim"])
                if cur_doc["page0"]["ssim"] < base_ssim - 0.015:
                    failures.append(
                        f"office_engine_cross_check.{case_key}: SSIM regressed "
                        f"{cur_doc['page0']['ssim']:.5f} < baseline {base_ssim:.5f} - 0.015"
                    )

    # 4. PDF round-trip + ruled table + determinism + malformed
    for rt_name, base_m in plat_base.get("pdf_roundtrip", {}).items():
        cur_m = current["pdf_roundtrip"].get(rt_name)
        if not cur_m:
            failures.append(f"pdf_roundtrip.{rt_name}: missing")
            continue
        if not cur_m.get("page_count_match", True):
            failures.append(
                f"pdf_roundtrip.{rt_name}: page count mismatch "
                f"orig={cur_m.get('orig_pages')} vs re={cur_m.get('re_pages')}"
            )
        calibrated = bool(base_m.get("calibrated_on_platform", True))
        cmp_page(f"pdf_rt:{rt_name}:p0", cur_m, base_m, rt_max_mm, rt_min_ssim, calibrated)

    for prof, r in current["ruled_table_import"].items():
        if not r["passed"]:
            failures.append(
                f"ruled_table_import.{prof}: failed "
                f"(pages={r['pages_rendered']}, tables={r['detected_tables']})"
            )

    if not current["deterministic_pdf"]["byte_identical"]:
        failures.append("deterministic_pdf: export-pdf --text-as-paths not byte-identical")

    for mc in current["malformed_checks"]:
        if not mc["passed"]:
            failures.append(
                f"malformed.{mc['file']}: failed "
                f"(exit_code={mc['exit_code']}, panicked={mc['panicked']})"
            )

    return failures


def seed_provisional_entries(
    target_plat: dict[str, Any], source_plat: dict[str, Any]
) -> dict[str, Any]:
    """Preserve all calibrated entries in `target_plat`, adding missing keys from `source_plat`
    marked explicitly with `calibrated_on_platform: false`."""
    merged = json.loads(json.dumps(target_plat))
    for section in ("hwp5_hwpx_pairs", "pdf_rasterizer_cross_check", "office_engine_cross_check"):
        t_sec = merged.setdefault(section, {})
        for k, v in source_plat.get(section, {}).items():
            if k not in t_sec:
                cloned = json.loads(json.dumps(v))
                cloned["calibrated_on_platform"] = False
                t_sec[k] = cloned
            elif section == "office_engine_cross_check":
                # Backfill text_recall field on pre-R3 entries without altering calibrated pixel metrics
                if "text_recall" not in t_sec[k] and "text_recall" in v:
                    t_sec[k]["text_recall"] = v["text_recall"]
                    t_sec[k]["ref_tokens"] = v.get("ref_tokens", 0)
                    t_sec[k]["office_text_chars"] = v.get("office_text_chars", 0)
    for k, v in source_plat.get("pdf_roundtrip", {}).items():
        t_rt = merged.setdefault("pdf_roundtrip", {})
        if k not in t_rt:
            cloned = json.loads(json.dumps(v))
            cloned["calibrated_on_platform"] = False
            t_rt[k] = cloned
    for key in ("ruled_table_import", "deterministic_pdf", "malformed_checks"):
        if key not in merged and key in source_plat:
            merged[key] = json.loads(json.dumps(source_plat[key]))
    return merged


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Independent reference visual parity & monotonic per-page quality ratchet."
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--update-baseline",
        "--update",
        dest="update_baseline",
        action="store_true",
        help="Measure and update docs/visual-baseline.json (enforces monotonic guard)",
    )
    mode.add_argument(
        "--check",
        action="store_true",
        help="Enforce per-page visual ratchet against docs/visual-baseline.json",
    )
    parser.add_argument(
        "--allow-regression",
        action="store_true",
        help="Permit baseline lowering or fixture removal during --update-baseline (requires --reason)",
    )
    parser.add_argument(
        "--reason",
        default="",
        help="Mandatory human explanation when --allow-regression is passed",
    )
    parser.add_argument(
        "--sync-provisional-platform",
        help="Seed missing fixtures into another platform profile (e.g. linux) as provisional",
    )
    parser.add_argument("--bin", dest="binary", help="Path to release hwp2x binary")
    parser.add_argument("--dpi", type=int, default=96, help="Render DPI (default: 96)")
    parser.add_argument("--baseline", default=str(BASELINE_PATH), help="Baseline JSON path")
    parser.add_argument("--report", default=str(DEFAULT_REPORT_PATH), help="Output JSON report path")
    parser.add_argument(
        "--require-pdftoppm", action="store_true", help="Fail closed if pdftoppm is missing"
    )
    parser.add_argument(
        "--require-soffice", action="store_true", help="Fail closed if soffice is missing"
    )
    parser.add_argument(
        "--platform", help="Override platform profile key (default: auto-detect macos/linux)"
    )
    args = parser.parse_args()

    if args.allow_regression and not args.reason.strip():
        sys.stderr.write("ERROR: --allow-regression requires a non-empty --reason \"...\"\n")
        return 2
    if args.reason.strip() and not args.allow_regression:
        sys.stderr.write("ERROR: --reason may only be used together with --allow-regression\n")
        return 2

    platform_key = detect_platform_key(args.platform)
    binary = resolve_binary(args.binary)
    pdftoppm = shutil.which("pdftoppm")
    pdftotext_bin = shutil.which("pdftotext")
    soffice = shutil.which("soffice") or (
        "/opt/homebrew/bin/soffice" if pathlib.Path("/opt/homebrew/bin/soffice").is_file() else None
    )

    if args.require_pdftoppm and not pdftoppm:
        sys.stderr.write("ERROR: pdftoppm is required (--require-pdftoppm) but not found in PATH\n")
        return 1
    if args.require_soffice and not soffice:
        sys.stderr.write("ERROR: soffice is required (--require-soffice) but not found in PATH\n")
        return 1

    with tempfile.TemporaryDirectory(prefix="hwp2x_vis_ratchet_") as td:
        measured = evaluate_all(binary, args.dpi, pathlib.Path(td), pdftoppm, pdftotext_bin, soffice)

    report_path = pathlib.Path(args.report)
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(json.dumps(measured, indent=2) + "\n", encoding="utf-8")

    baseline_path = pathlib.Path(args.baseline)
    if args.update_baseline:
        existing_platforms: dict[str, Any] = {}
        waivers: list[dict[str, Any]] = []
        if baseline_path.is_file():
            prev = json.loads(baseline_path.read_text(encoding="utf-8"))
            if isinstance(prev.get("platforms"), dict):
                existing_platforms = dict(prev["platforms"])
            if isinstance(prev.get("regression_waivers"), list):
                waivers = list(prev["regression_waivers"])

        new_plat = {
            "hwp5_hwpx_pairs": measured["hwp5_hwpx_pairs"],
            "pdf_rasterizer_cross_check": measured["pdf_rasterizer_cross_check"],
            "office_engine_cross_check": measured["office_engine_cross_check"],
            "pdf_roundtrip": measured["pdf_roundtrip"],
            "ruled_table_import": measured["ruled_table_import"],
            "deterministic_pdf": measured["deterministic_pdf"],
            "malformed_checks": measured["malformed_checks"],
        }

        if platform_key in existing_platforms:
            mono_violations = check_monotonic_update(existing_platforms[platform_key], new_plat)
            if mono_violations:
                if not args.allow_regression:
                    sys.stderr.write(
                        f"\nMONOTONIC_BASELINE_GUARD=FAIL platform={platform_key} "
                        f"({len(mono_violations)} regressions; pass --allow-regression --reason \"...\" to override):\n"
                    )
                    for v in mono_violations:
                        sys.stderr.write(f"  - {v}\n")
                    return 1
                waivers.append(
                    {
                        "platform": platform_key,
                        "reason": args.reason.strip(),
                        "override_count": len(mono_violations),
                        "details": mono_violations,
                    }
                )

        existing_platforms[platform_key] = new_plat
        if args.sync_provisional_platform and args.sync_provisional_platform != platform_key:
            other_key = args.sync_provisional_platform
            existing_platforms[other_key] = seed_provisional_entries(
                existing_platforms.get(other_key, {}), new_plat
            )

        payload: dict[str, Any] = {
            "schema_version": 4,
            "dpi": args.dpi,
            "oracle_summary": measured["oracle_summary"],
            "ratchet_epsilons": {
                "mismatch_percent": 0.25,
                "ssim": 0.005,
                "fg_accuracy": 0.015,
                "ink_iou": 0.015,
            },
            "provisional_transfer_epsilons": {
                "mismatch_percent": 4.0,
                "ssim": 0.03,
                "fg_accuracy": 0.15,
                "ink_iou": 0.20,
            },
            "floors": {
                "hwp5_hwpx_max_mismatch_percent": 1.0,
                "hwp5_hwpx_min_ssim": 0.98,
                "pdf_rasterizer_max_mismatch_percent": 25.0,
                "pdf_rasterizer_min_ssim": 0.95,
                "pdf_roundtrip_max_mismatch_percent": 2.5,
                "pdf_roundtrip_min_ssim": 0.90,
                "office_engine_min_ssim": 0.60,
                "office_engine_min_text_recall": 0.90,
                "office_native_hwp3_min_text_recall": 0.60,
            },
            "regression_waivers": waivers,
            "platforms": existing_platforms,
        }
        baseline_path.parent.mkdir(parents=True, exist_ok=True)
        baseline_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        summ = measured["oracle_summary"]
        print(
            f"\nUPDATED: {baseline_path.relative_to(ROOT)} (platform={platform_key}, "
            f"poppler_docs={summ['independent_poppler_docs']}, "
            f"poppler_pages={summ['independent_poppler_pages']}, "
            f"office_cases={summ['independent_office_cases']}, "
            f"independent_oracle_share={summ['independent_oracle_share_percent']}%)"
        )
        return 0

    if not baseline_path.is_file():
        sys.stderr.write(f"FAIL: missing visual baseline {baseline_path}\n")
        return 1
    baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
    failures = check_ratchet(
        measured, baseline, platform_key, args.require_pdftoppm, args.require_soffice
    )
    if failures:
        sys.stderr.write(
            f"\nVISUAL_RATCHET=FAIL platform={platform_key} ({len(failures)} violations):\n"
        )
        for f in failures:
            sys.stderr.write(f"  - {f}\n")
        return 1

    summ = measured["oracle_summary"]
    n_pairs = sum(len(v["pages"]) for v in measured["hwp5_hwpx_pairs"].values())
    print(
        f"\nVISUAL_RATCHET=PASS platform={platform_key} pair_pages={n_pairs} "
        f"pdf_xcheck_docs={summ['independent_poppler_docs']} "
        f"pdf_xcheck_pages={summ['independent_poppler_pages']} "
        f"office_cases={summ['independent_office_cases']} "
        f"independent_oracle_share={summ['independent_oracle_share_percent']}% "
        f"malformed={len(measured['malformed_checks'])} violations=0"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
