#!/usr/bin/env python3
"""Independent reference visual parity & per-document/per-page quality ratchet for hwp2x.

Evaluates four independent visual verification suites at 96 DPI (stdlib Python 3 only):
  1. hwp5_hwpx_pairs: all pages of tracked HWP 5.0 <-> HWPX fixture pairs.
  2. pdf_rasterizer_cross_check: direct `hwp2x export-png` vs independent Poppler
     `pdftoppm` rasterization of `hwp2x export-pdf --text-as-paths` across synthetic
     valid fixtures AND external permissive Apache-2.0 HWP 5.0 / HWPX fixtures.
  3. office_engine_cross_check: `hwp2x` ODT/DOCX interop export + native HWP 3.x
     rendered through headless `soffice --convert-to pdf` -> `pdftoppm`.
  4. pdf_roundtrip + deterministic_pdf (`cmp -s`) + malformed fail-closed checks.

Computes per-page mismatch %, 8x8 block SSIM, MAE, foreground F1 accuracy, and
foreground Ink IoU, and enforces a strict per-document/per-page quality ratchet
against `docs/visual-baseline.json`.
"""

from __future__ import annotations

import argparse
import glob
import json
import math
import os
import pathlib
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORPUS_DIR = ROOT / "fixtures" / "samples"
BASELINE_PATH = ROOT / "docs" / "visual-baseline.json"
DEFAULT_REPORT_PATH = ROOT / "target" / "visual-regression" / "visual_parity_report.json"

PNG_SIG = b"\x89PNG\r\n\x1a\n"
INK_LUM_THRESHOLD = 245.0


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

    # Unfilter scanlines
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
            "mismatch_percent": 0.0,
            "ssim": 1.0,
            "mae": 0.0,
            "fg_accuracy": 1.0,
            "ink_iou": 1.0,
            "ink_pixels_a": 0,
            "ink_pixels_b": 0,
        }

    # Normalize onto white opaque background for consistent cross-rasterizer luminance
    lum_a = [255.0] * total
    lum_b = [255.0] * total
    mismatched = 0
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
            if fa and fb:
                tp += 1
            elif fa and not fb:
                fp += 1
            elif fb and not fa:
                fn += 1

    # 8x8 non-overlapping block SSIM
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
    ink_iou = 1.0 if union == 0 else (tp / union)
    fg_denom = 2 * tp + fp + fn
    fg_accuracy = 1.0 if fg_denom == 0 else ((2 * tp) / fg_denom)

    return {
        "width": w,
        "height": h,
        "width_a": wa,
        "height_a": ha,
        "width_b": wb,
        "height_b": hb,
        "mismatch_percent": round(mismatched * 100.0 / total, 4),
        "ssim": round(ssim, 5),
        "mae": round(abs_err_sum / (total * 3.0), 4),
        "fg_accuracy": round(fg_accuracy, 5),
        "ink_iou": round(ink_iou, 5),
        "ink_pixels_a": ink_a,
        "ink_pixels_b": ink_b,
    }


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
    raise FileNotFoundError("release hwp2x binary not found; build with `cargo build --release --bin hwp2x`")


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


def evaluate_all(
    binary: pathlib.Path,
    dpi: int,
    out_dir: pathlib.Path,
    pdftoppm: str | None,
    soffice: str | None,
) -> dict[str, Any]:
    out_dir.mkdir(parents=True, exist_ok=True)

    # 1. Tracked HWP5 <-> HWPX Cross-Format Pairs (ALL pages)
    print(f"--- [1/5] Tracked HWP5 <-> HWPX Cross-Format Parity (All Pages @ {dpi} DPI) ---")
    pair_stems = ["multipage_report", "sample_demo", "typography_math"]
    hwp5_hwpx_pairs: dict[str, Any] = {}
    for stem in pair_stems:
        hwp_p = CORPUS_DIR / "valid" / f"{stem}.hwp"
        hwpx_p = CORPUS_DIR / "valid" / f"{stem}.hwpx"
        pngs_hwp = export_hwp2x_pngs(binary, hwp_p, out_dir / "pairs" / f"{stem}_hwp", dpi)
        pngs_hwpx = export_hwp2x_pngs(binary, hwpx_p, out_dir / "pairs" / f"{stem}_hwpx", dpi)
        page_metrics = []
        page_count_match = len(pngs_hwp) == len(pngs_hwpx)
        for p_idx, (pa, pb) in enumerate(zip(pngs_hwp, pngs_hwpx)):
            m = compute_image_metrics(pa, pb)
            m["page"] = p_idx
            page_metrics.append(m)
            print(
                f"  {stem} p{p_idx}: mismatch={m['mismatch_percent']:6.3f}%  "
                f"SSIM={m['ssim']:.5f}  FG={m['fg_accuracy']:.4f}  IoU={m['ink_iou']:.4f}  MAE={m['mae']:.3f}"
            )
        hwp5_hwpx_pairs[stem] = {
            "hwp_pages": len(pngs_hwp),
            "hwpx_pages": len(pngs_hwpx),
            "page_count_match": page_count_match,
            "pages": page_metrics,
        }

    # 2. Independent PDF Rasterizer Cross-Check (hwp2x PNG vs export-pdf --text-as-paths -> pdftoppm)
    pdf_cross_check: dict[str, Any] = {}
    if pdftoppm:
        print(f"\n--- [2/5] Independent PDF Rasterizer Cross-Check (hwp2x PNG vs Poppler pdftoppm @ {dpi} DPI) ---")
        cross_targets = [
            "valid/sample_demo.hwp",
            "valid/multipage_report.hwp",
            "valid/typography_math.hwp",
            "valid/legacy_johab.hwp",
            "valid/distribution_viewtext.hwp",
            "valid/chart_shape.hwpx",
            "external/hwplib_table.hwp",
            "external/hwplib_equation.hwp",
            "external/hwplib_header_footer.hwp",
            "external/hwplib_merging_cell.hwp",
            "external/hwplib_footnote_endnote.hwp",
            "external/hwpxlib_simple_table.hwpx",
            "external/hwpxlib_simple_equation.hwpx",
            "external/hwpxlib_header_footer.hwpx",
            "external/hwpxlib_pagesize_margin.hwpx",
            "external/hwpxlib_change_track.hwpx",
        ]
        for rel in cross_targets:
            src = CORPUS_DIR / rel
            tag = rel.replace("/", "_").replace(".", "_")
            direct_pngs = export_hwp2x_pngs(binary, src, out_dir / "pdf_xcheck" / f"{tag}_direct", dpi)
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
            page_metrics = []
            for p_idx, (pa, pb) in enumerate(zip(direct_pngs, poppler_pngs)):
                m = compute_image_metrics(pa, pb)
                m["page"] = p_idx
                page_metrics.append(m)
                print(
                    f"  {rel:<38} p{p_idx}: mismatch={m['mismatch_percent']:6.3f}%  "
                    f"SSIM={m['ssim']:.5f}  FG={m['fg_accuracy']:.4f}  IoU={m['ink_iou']:.4f}  MAE={m['mae']:.3f}"
                )
            pdf_cross_check[rel] = {
                "direct_pages": len(direct_pngs),
                "poppler_pages": len(poppler_pngs),
                "page_count_match": len(direct_pngs) == len(poppler_pngs),
                "pages": page_metrics,
            }
    else:
        print("\n--- [2/5] Independent PDF Rasterizer Cross-Check (SKIPPED: pdftoppm unavailable) ---")

    # 3. Independent Office Layout Engine Cross-Check (soffice -> pdftoppm)
    office_cross_check: dict[str, Any] = {}
    if soffice and pdftoppm:
        print(f"\n--- [3/5] Independent Headless Office Engine Cross-Check (soffice -> pdftoppm @ {dpi} DPI) ---")
        # (a) Native HWP 3.x direct import by soffice
        office_cases: list[tuple[str, str, str]] = [
            ("valid/legacy_johab.hwp", "native_hwp3", "valid/legacy_johab.hwp"),
            ("valid/sample_demo.hwp", "odt", "valid/sample_demo.hwp"),
            ("valid/sample_demo.hwp", "docx", "valid/sample_demo.hwp"),
            ("external/hwplib_table.hwp", "odt", "external/hwplib_table.hwp"),
            ("external/hwpxlib_simple_table.hwpx", "odt", "external/hwpxlib_simple_table.hwpx"),
        ]
        soffice_profile = out_dir / "soffice_profile"
        soffice_profile.mkdir(parents=True, exist_ok=True)
        for rel, mode, src_rel in office_cases:
            src = CORPUS_DIR / src_rel
            case_key = f"{rel}::{mode}"
            tag = case_key.replace("/", "_").replace("::", "_").replace(".", "_")
            direct_pngs = export_hwp2x_pngs(binary, src, out_dir / "office_xcheck" / f"{tag}_direct", dpi)
            conv_dir = out_dir / "office_xcheck" / f"{tag}_conv"
            conv_dir.mkdir(parents=True, exist_ok=True)

            if mode == "native_hwp3":
                office_input = src
            else:
                office_input = conv_dir / f"exported.{mode}"
                subprocess.run(
                    [str(binary), "interop-export", str(src), "--format", mode, "-o", str(office_input)],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )

            subprocess.run(
                [
                    soffice,
                    f"-env:UserInstallation=file://{soffice_profile}",
                    "--headless",
                    "--convert-to",
                    "pdf",
                    "--outdir",
                    str(conv_dir),
                    str(office_input),
                ],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            pdfs = sorted(conv_dir.glob("*.pdf"))
            if not pdfs:
                raise RuntimeError(f"soffice produced 0 PDFs for {case_key}")
            ref_pngs = rasterize_pdf_pdftoppm(
                pdftoppm, pdfs[0], out_dir / "office_xcheck" / f"{tag}_ref", dpi
            )
            m0 = compute_image_metrics(direct_pngs[0], ref_pngs[0])
            m0["page"] = 0
            office_cross_check[case_key] = {
                "direct_pages": len(direct_pngs),
                "office_pages": len(ref_pngs),
                "page_count_match": len(direct_pngs) == len(ref_pngs),
                "page0": m0,
            }
            print(
                f"  {case_key:<48} pages={len(direct_pngs)}/{len(ref_pngs)}  "
                f"SSIM={m0['ssim']:.5f}  FG={m0['fg_accuracy']:.4f}  IoU={m0['ink_iou']:.4f}  "
                f"ink={m0['ink_pixels_a']}/{m0['ink_pixels_b']}"
            )
    else:
        print("\n--- [3/5] Independent Headless Office Engine Cross-Check (SKIPPED: soffice/pdftoppm unavailable) ---")

    # 4. PDF Round-Trip + Deterministic PDF (cmp -s)
    print(f"\n--- [4/5] Tracked PDF Round-Trip & Byte-Identical Determinism ---")
    pdf_roundtrip: dict[str, Any] = {}
    for rt_name in ("distribution_viewtext.hwp", "legacy_johab.hwp"):
        rt_src = CORPUS_DIR / "valid" / rt_name
        tag = rt_src.stem
        rt_pdf = out_dir / "pdf_rt" / f"{tag}.pdf"
        rt_hwpx = out_dir / "pdf_rt" / f"{tag}_re.hwpx"
        rt_pdf.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run([str(binary), "export-pdf", str(rt_src), "-o", str(rt_pdf)], check=True, stdout=subprocess.DEVNULL)
        subprocess.run(
            [str(binary), "import-pdf", str(rt_pdf), "-o", str(rt_hwpx), "--profile", "fidelity"],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        p_orig = export_hwp2x_pngs(binary, rt_src, out_dir / "pdf_rt" / f"{tag}_orig", dpi)[0]
        p_re = export_hwp2x_pngs(binary, rt_hwpx, out_dir / "pdf_rt" / f"{tag}_re", dpi)[0]
        m = compute_image_metrics(p_orig, p_re)
        m["page"] = 0
        pdf_roundtrip[rt_name] = m
        print(
            f"  {rt_name:<30} -> PDF -> HWPX: mismatch={m['mismatch_percent']:6.3f}%  "
            f"SSIM={m['ssim']:.5f}  FG={m['fg_accuracy']:.4f}  IoU={m['ink_iou']:.4f}"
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
    subprocess.run([str(binary), "export-pdf", str(sample_hwp), "-o", str(det_a), "--text-as-paths"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run([str(binary), "export-pdf", str(sample_hwp), "-o", str(det_b), "--text-as-paths"], check=True, stdout=subprocess.DEVNULL)
    det_ok = det_a.read_bytes() == det_b.read_bytes() and det_a.stat().st_size > 0
    print(f"  deterministic PDF (--text-as-paths): byte_identical={det_ok} ({det_a.stat().st_size} bytes)")

    # 5. Malformed Fail-Closed Checks
    print(f"\n--- [5/5] Malformed Fail-Closed Suite ---")
    malformed_dir = CORPUS_DIR / "malformed"
    malformed_results = []
    for mpath in sorted(p for p in malformed_dir.iterdir() if p.is_file()):
        if mpath.suffix == ".pdf":
            cmd = [str(binary), "import-pdf", str(mpath), "-o", str(out_dir / "pdf_rt" / f"mal_{mpath.stem}.hwpx")]
        else:
            cmd = [str(binary), "info", str(mpath)]
        proc = subprocess.run(cmd, capture_output=True, text=True)
        panicked = "panicked at" in proc.stderr or proc.returncode < 0
        passed = proc.returncode != 0 and not panicked
        malformed_results.append({
            "file": mpath.name,
            "exit_code": proc.returncode,
            "panicked": panicked,
            "passed": passed,
        })
        print(f"  [{'PASS' if passed else 'FAIL'}] {mpath.name:<28} exit_code={proc.returncode} panicked={panicked}")

    return {
        "schema_version": 2,
        "dpi": dpi,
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

    floors = baseline.get("floors", {})
    pair_max_mm = float(floors.get("hwp5_hwpx_max_mismatch_percent", 1.0))
    pair_min_ssim = float(floors.get("hwp5_hwpx_min_ssim", 0.98))
    pdf_x_max_mm = float(floors.get("pdf_rasterizer_max_mismatch_percent", 9.0))
    pdf_x_min_ssim = float(floors.get("pdf_rasterizer_min_ssim", 0.97))
    rt_max_mm = float(floors.get("pdf_roundtrip_max_mismatch_percent", 2.5))
    rt_min_ssim = float(floors.get("pdf_roundtrip_min_ssim", 0.90))

    platforms = baseline.get("platforms")
    if isinstance(platforms, dict):
        if platform_key not in platforms:
            return [f"visual-baseline.json missing platform profile '{platform_key}'"]
        plat_base = platforms[platform_key]
    else:
        plat_base = baseline

    def cmp_page(label: str, cur: dict[str, Any], base: dict[str, Any], max_mm: float, min_ssim: float) -> None:
        if cur["mismatch_percent"] > max_mm:
            failures.append(f"{label}: mismatch {cur['mismatch_percent']:.4f}% > hard floor {max_mm:.2f}%")
        if cur["ssim"] < min_ssim:
            failures.append(f"{label}: SSIM {cur['ssim']:.5f} < hard floor {min_ssim:.4f}")
        if cur["mismatch_percent"] > base["mismatch_percent"] + eps_mismatch:
            failures.append(
                f"{label}: mismatch regressed {cur['mismatch_percent']:.4f}% > "
                f"baseline {base['mismatch_percent']:.4f}% + {eps_mismatch}"
            )
        if cur["ssim"] < base["ssim"] - eps_ssim:
            failures.append(
                f"{label}: SSIM regressed {cur['ssim']:.5f} < baseline {base['ssim']:.5f} - {eps_ssim}"
            )
        if cur["fg_accuracy"] < base["fg_accuracy"] - eps_fg:
            failures.append(
                f"{label}: FG accuracy regressed {cur['fg_accuracy']:.5f} < "
                f"baseline {base['fg_accuracy']:.5f} - {eps_fg}"
            )
        if cur["ink_iou"] < base["ink_iou"] - eps_iou:
            failures.append(
                f"{label}: Ink IoU regressed {cur['ink_iou']:.5f} < "
                f"baseline {base['ink_iou']:.5f} - {eps_iou}"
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
            cmp_page(f"pair:{stem}:p{cp['page']}", cp, bp, pair_max_mm, pair_min_ssim)

    # 2. Independent Poppler pdftoppm cross-check
    if require_pdftoppm and not current["pdf_rasterizer_cross_check"]:
        failures.append("pdf_rasterizer_cross_check: pdftoppm required but missing")
    elif current["pdf_rasterizer_cross_check"]:
        for rel, base_doc in plat_base.get("pdf_rasterizer_cross_check", {}).items():
            cur_doc = current["pdf_rasterizer_cross_check"].get(rel)
            if not cur_doc:
                failures.append(f"pdf_rasterizer_cross_check.{rel}: missing from current run")
                continue
            if not cur_doc["page_count_match"] or cur_doc["direct_pages"] != base_doc["direct_pages"]:
                failures.append(
                    f"pdf_rasterizer_cross_check.{rel}: page count mismatch "
                    f"cur=({cur_doc['direct_pages']},{cur_doc['poppler_pages']}) vs base={base_doc['direct_pages']}"
                )
                continue
            for cp, bp in zip(cur_doc["pages"], base_doc["pages"]):
                cmp_page(f"pdf_xcheck:{rel}:p{cp['page']}", cp, bp, pdf_x_max_mm, pdf_x_min_ssim)

    # 3. Independent office layout engine (soffice) cross-check
    # Uses cross-platform structural + ink + minimum SSIM floors (fonts differ slightly macOS vs Linux).
    if require_soffice and not current["office_engine_cross_check"]:
        failures.append("office_engine_cross_check: soffice required but missing")
    elif current["office_engine_cross_check"]:
        office_min_ssim = float(floors.get("office_engine_min_ssim", 0.65))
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
            if cur_doc["page0"]["ssim"] < office_min_ssim:
                failures.append(
                    f"office_engine_cross_check.{case_key}: SSIM {cur_doc['page0']['ssim']:.5f} "
                    f"< floor {office_min_ssim:.4f}"
                )

    # 4. PDF round-trip + ruled table + determinism + malformed
    for rt_name, base_m in plat_base.get("pdf_roundtrip", {}).items():
        cur_m = current["pdf_roundtrip"].get(rt_name)
        if not cur_m:
            failures.append(f"pdf_roundtrip.{rt_name}: missing")
            continue
        cmp_page(f"pdf_rt:{rt_name}:p0", cur_m, base_m, rt_max_mm, rt_min_ssim)

    for prof, r in current["ruled_table_import"].items():
        if not r["passed"]:
            failures.append(f"ruled_table_import.{prof}: failed (pages={r['pages_rendered']}, tables={r['detected_tables']})")

    if not current["deterministic_pdf"]["byte_identical"]:
        failures.append("deterministic_pdf: export-pdf --text-as-paths not byte-identical")

    for mc in current["malformed_checks"]:
        if not mc["passed"]:
            failures.append(
                f"malformed.{mc['file']}: failed (exit_code={mc['exit_code']}, panicked={mc['panicked']})"
            )

    return failures


def main() -> int:
    parser = argparse.ArgumentParser(description="Independent reference visual parity & quality ratchet.")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--update", action="store_true", help="Measure and write docs/visual-baseline.json")
    mode.add_argument("--check", action="store_true", help="Enforce per-page visual ratchet against docs/visual-baseline.json")
    parser.add_argument("--bin", dest="binary", help="Path to release hwp2x binary")
    parser.add_argument("--dpi", type=int, default=96, help="Render DPI (default: 96)")
    parser.add_argument("--baseline", default=str(BASELINE_PATH), help="Baseline JSON path")
    parser.add_argument("--report", default=str(DEFAULT_REPORT_PATH), help="Output JSON report path")
    parser.add_argument("--require-pdftoppm", action="store_true", help="Fail closed if pdftoppm is missing")
    parser.add_argument("--require-soffice", action="store_true", help="Fail closed if soffice is missing")
    parser.add_argument("--platform", help="Override platform profile key (default: auto-detect macos/linux)")
    args = parser.parse_args()

    platform_key = detect_platform_key(args.platform)
    binary = resolve_binary(args.binary)
    pdftoppm = shutil.which("pdftoppm")
    soffice = shutil.which("soffice") or ("/opt/homebrew/bin/soffice" if pathlib.Path("/opt/homebrew/bin/soffice").is_file() else None)

    if args.require_pdftoppm and not pdftoppm:
        sys.stderr.write("ERROR: pdftoppm is required (--require-pdftoppm) but not found in PATH\n")
        return 1
    if args.require_soffice and not soffice:
        sys.stderr.write("ERROR: soffice is required (--require-soffice) but not found in PATH\n")
        return 1

    with tempfile.TemporaryDirectory(prefix="hwp2x_vis_ratchet_") as td:
        measured = evaluate_all(binary, args.dpi, pathlib.Path(td), pdftoppm, soffice)

    report_path = pathlib.Path(args.report)
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(json.dumps(measured, indent=2) + "\n", encoding="utf-8")

    baseline_path = pathlib.Path(args.baseline)
    if args.update:
        existing_platforms: dict[str, Any] = {}
        if baseline_path.is_file():
            prev = json.loads(baseline_path.read_text(encoding="utf-8"))
            if isinstance(prev.get("platforms"), dict):
                existing_platforms = dict(prev["platforms"])
        existing_platforms[platform_key] = {
            "hwp5_hwpx_pairs": measured["hwp5_hwpx_pairs"],
            "pdf_rasterizer_cross_check": measured["pdf_rasterizer_cross_check"],
            "office_engine_cross_check": measured["office_engine_cross_check"],
            "pdf_roundtrip": measured["pdf_roundtrip"],
            "ruled_table_import": measured["ruled_table_import"],
            "deterministic_pdf": measured["deterministic_pdf"],
            "malformed_checks": measured["malformed_checks"],
        }
        payload = {
            "schema_version": 3,
            "dpi": args.dpi,
            "ratchet_epsilons": {
                "mismatch_percent": 0.25,
                "ssim": 0.005,
                "fg_accuracy": 0.015,
                "ink_iou": 0.015,
            },
            "floors": {
                "hwp5_hwpx_max_mismatch_percent": 1.0,
                "hwp5_hwpx_min_ssim": 0.98,
                "pdf_rasterizer_max_mismatch_percent": 9.0,
                "pdf_rasterizer_min_ssim": 0.97,
                "pdf_roundtrip_max_mismatch_percent": 2.5,
                "pdf_roundtrip_min_ssim": 0.90,
                "office_engine_min_ssim": 0.65,
            },
            "platforms": existing_platforms,
        }
        baseline_path.parent.mkdir(parents=True, exist_ok=True)
        baseline_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"\nUPDATED: {baseline_path.relative_to(ROOT)} (platform={platform_key})")
        return 0

    if not baseline_path.is_file():
        sys.stderr.write(f"FAIL: missing visual baseline {baseline_path}\n")
        return 1
    baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
    failures = check_ratchet(
        measured, baseline, platform_key, args.require_pdftoppm, args.require_soffice
    )
    if failures:
        sys.stderr.write(f"\nVISUAL_RATCHET=FAIL platform={platform_key} ({len(failures)} violations):\n")
        for f in failures:
            sys.stderr.write(f"  - {f}\n")
        return 1

    n_pairs = sum(len(v["pages"]) for v in measured["hwp5_hwpx_pairs"].values())
    n_pdfx = sum(len(v["pages"]) for v in measured["pdf_rasterizer_cross_check"].values())
    n_off = len(measured["office_engine_cross_check"])
    print(
        f"\nVISUAL_RATCHET=PASS platform={platform_key} pair_pages={n_pairs} pdf_xcheck_pages={n_pdfx} "
        f"office_cases={n_off} malformed={len(measured['malformed_checks'])} violations=0"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
