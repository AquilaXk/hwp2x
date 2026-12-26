//! Tracked sample corpus integrity, round-trip, visual parity, decryption, and fail-closed suite.
//!
//! Loads fixtures dynamically via `std::fs::read` (never `include_bytes!`) so `fixtures/`
//! remains excluded from the published `.crate` tarball. If the tracked corpus directory is
//! absent (for example inside `cargo package` verification), tests skip cleanly unless
//! `HWP2X_REQUIRE_CORPUS=1` is set in the environment, in which case they fail closed.

use hwp2x::{
    ImportProfile, ParseLimits, PdfImportOptions, PdfRenderOptions, RenderProfile,
    ValidationProfile, import_pdf_bytes, layout_document_to_paint_document,
    parse_bytes_with_limits, render_paint_document_to_pdf, render_paint_document_to_svg,
    render_paint_page_to_png, validate_document,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

const MANIFEST_HEADER: &str = "rel_path\tsize_bytes\tsha256\tsource\tlicense\tcategory";
const FIXTURE_PASSWORD: &str = "123456";
const MAX_CORPUS_BYTES: usize = 4 * 1024 * 1024;
const MIN_CORPUS_COUNT: usize = 60;
const MIN_EXTERNAL_CORPUS_COUNT: usize = 40;
const VISUAL_DIFF_THRESHOLD_PERCENT: f64 = 2.0;

#[derive(Debug, Clone)]
struct ManifestRow {
    rel_path: String,
    size_bytes: usize,
    sha256: String,
    source: String,
    license: String,
    category: String,
}

fn corpus_root_or_skip() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("samples");
    let manifest = root.join("MANIFEST.sha256.tsv");
    if manifest.is_file() {
        return Some(root);
    }
    if std::env::var("HWP2X_REQUIRE_CORPUS").ok().as_deref() == Some("1") {
        panic!(
            "HWP2X_REQUIRE_CORPUS=1 is set, but tracked corpus manifest is missing: {}",
            manifest.display()
        );
    }
    None
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha256(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

struct PngDiffSummary {
    mismatch_percent: f64,
    ssim_approx: f64,
}

fn decode_png_rgba(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("png header");
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("png frame");
    let raw = &buf[..info.buffer_size()];
    let mut rgba = Vec::with_capacity((info.width as usize) * (info.height as usize) * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        other => panic!("unsupported PNG color type: {other:?}"),
    }
    (info.width, info.height, rgba)
}

fn compare_png_bytes_local(a: &[u8], b: &[u8]) -> PngDiffSummary {
    let (wa, ha, pa) = decode_png_rgba(a);
    let (wb, hb, pb) = decode_png_rgba(b);
    let w = wa.max(wb);
    let h = ha.max(hb);
    let total = (w as u64) * (h as u64);
    if total == 0 {
        return PngDiffSummary {
            mismatch_percent: 0.0,
            ssim_approx: 1.0,
        };
    }
    let mut mismatched = 0u64;
    let mut mean_a = 0.0f64;
    let mut mean_b = 0.0f64;
    let mut lum_a = Vec::with_capacity(total as usize);
    let mut lum_b = Vec::with_capacity(total as usize);
    for y in 0..h {
        for x in 0..w {
            let ca = if x < wa && y < ha {
                let i = ((y * wa + x) as usize) * 4;
                [pa[i], pa[i + 1], pa[i + 2], pa[i + 3]]
            } else {
                [0, 0, 0, 0]
            };
            let cb = if x < wb && y < hb {
                let i = ((y * wb + x) as usize) * 4;
                [pb[i], pb[i + 1], pb[i + 2], pb[i + 3]]
            } else {
                [0, 0, 0, 0]
            };
            let max_diff = ca
                .iter()
                .zip(cb.iter())
                .map(|(&u, &v)| u.abs_diff(v))
                .max()
                .unwrap_or(0);
            if max_diff > 4 {
                mismatched += 1;
            }
            let la = 0.299 * (ca[0] as f64) + 0.587 * (ca[1] as f64) + 0.114 * (ca[2] as f64);
            let lb = 0.299 * (cb[0] as f64) + 0.587 * (cb[1] as f64) + 0.114 * (cb[2] as f64);
            mean_a += la;
            mean_b += lb;
            lum_a.push(la);
            lum_b.push(lb);
        }
    }
    let n = total as f64;
    mean_a /= n;
    mean_b /= n;
    let mut var_a = 0.0f64;
    let mut var_b = 0.0f64;
    let mut cov = 0.0f64;
    for (la, lb) in lum_a.iter().zip(lum_b.iter()) {
        let da = la - mean_a;
        let db = lb - mean_b;
        var_a += da * da;
        var_b += db * db;
        cov += da * db;
    }
    var_a /= n;
    var_b /= n;
    cov /= n;
    let c1 = (0.01 * 255.0_f64).powi(2);
    let c2 = (0.03 * 255.0_f64).powi(2);
    let ssim_approx = ((2.0 * mean_a * mean_b + c1) * (2.0 * cov + c2))
        / ((mean_a * mean_a + mean_b * mean_b + c1) * (var_a + var_b + c2));
    PngDiffSummary {
        mismatch_percent: (mismatched as f64) * 100.0 / n,
        ssim_approx,
    }
}

fn load_manifest(root: &Path) -> Vec<ManifestRow> {
    let manifest_path = root.join("MANIFEST.sha256.tsv");
    let text = fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", manifest_path.display()));
    let mut lines = text.lines();
    let header = lines.next().expect("MANIFEST.sha256.tsv must not be empty");
    assert_eq!(
        header, MANIFEST_HEADER,
        "unexpected MANIFEST.sha256.tsv header"
    );

    let mut rows = Vec::new();
    for (idx, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(
            cols.len(),
            6,
            "MANIFEST.sha256.tsv line {} expected 6 TSV columns, got {}",
            idx + 2,
            cols.len()
        );
        let size_bytes = cols[1].parse::<usize>().unwrap_or_else(|e| {
            panic!("invalid size_bytes on line {} ({}): {e}", idx + 2, cols[1])
        });
        rows.push(ManifestRow {
            rel_path: cols[0].to_string(),
            size_bytes,
            sha256: cols[2].to_string(),
            source: cols[3].to_string(),
            license: cols[4].to_string(),
            category: cols[5].to_string(),
        });
    }
    rows
}

fn collect_files_recursive(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read directory {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, base, out);
        } else if path.is_file() {
            let rel = path
                .strip_prefix(base)
                .expect("strip prefix")
                .to_string_lossy()
                .replace('\\', "/");
            if rel != "MANIFEST.sha256.tsv" {
                out.insert(rel);
            }
        }
    }
}

#[test]
fn manifest_integrity_sha256_size_and_no_untracked_files() {
    let Some(root) = corpus_root_or_skip() else {
        return;
    };
    let rows = load_manifest(&root);
    assert!(
        rows.len() >= MIN_CORPUS_COUNT,
        "expected >= {MIN_CORPUS_COUNT} tracked fixtures, found {}",
        rows.len()
    );

    let allowed_licenses = [
        "Apache-2.0",
        "MIT",
        "MIT OR Apache-2.0",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "ISC",
        "Zlib",
        "CC0-1.0",
        "OFL-1.1",
    ];
    let allowed_categories = ["hwp5", "hwp3", "hwpx", "hml", "pdf", "adversarial"];

    let mut listed_paths = BTreeSet::new();
    let mut seen_hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut total_bytes: usize = 0;

    for row in &rows {
        assert!(
            allowed_licenses.contains(&row.license.as_str()),
            "disallowed license '{}' for {}",
            row.license,
            row.rel_path
        );
        assert!(
            allowed_categories.contains(&row.category.as_str()),
            "unknown category '{}' for {}",
            row.category,
            row.rel_path
        );
        assert!(
            !row.source.trim().is_empty(),
            "empty source column for {}",
            row.rel_path
        );
        assert!(
            listed_paths.insert(row.rel_path.clone()),
            "duplicate rel_path in manifest: {}",
            row.rel_path
        );

        let full_path = root.join(&row.rel_path);
        let bytes = fs::read(&full_path)
            .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", full_path.display()));
        assert_eq!(
            bytes.len(),
            row.size_bytes,
            "byte size mismatch for {}",
            row.rel_path
        );
        let actual_sha = sha256_hex(&bytes);
        assert_eq!(
            actual_sha, row.sha256,
            "SHA-256 mismatch for {}",
            row.rel_path
        );
        if let Some(prev) = seen_hashes.insert(actual_sha, row.rel_path.clone()) {
            panic!(
                "duplicate SHA-256 hash between {} and {}",
                prev, row.rel_path
            );
        }
        total_bytes += bytes.len();
    }

    assert!(
        total_bytes <= MAX_CORPUS_BYTES,
        "tracked corpus total size ({total_bytes} bytes) exceeds 4 MiB ceiling"
    );

    let mut on_disk = BTreeSet::new();
    collect_files_recursive(&root, &root, &mut on_disk);
    assert_eq!(
        on_disk, listed_paths,
        "fixtures/samples/ files on disk must match MANIFEST.sha256.tsv exactly (0 untracked, 0 missing)"
    );
}

fn doc_plain_text(doc: &hwp2x::Document) -> String {
    doc.sections
        .iter()
        .flat_map(|s| s.paragraphs.iter().map(hwp2x::model::Paragraph::plain_text))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn valid_fixtures_parse_validate_render_and_roundtrip() {
    let Some(root) = corpus_root_or_skip() else {
        return;
    };
    let rows = load_manifest(&root);
    let limits = ParseLimits::standard();
    let mut checked_valid = 0usize;

    for row in rows
        .iter()
        .filter(|r| r.rel_path.starts_with("valid/") && !r.rel_path.contains("encrypted_"))
    {
        let bytes = fs::read(root.join(&row.rel_path))
            .unwrap_or_else(|e| panic!("read {}: {e}", row.rel_path));

        if row.category == "pdf" {
            for profile in [ImportProfile::Editable, ImportProfile::Fidelity] {
                let opts = PdfImportOptions::new().with_profile(profile);
                let imported = import_pdf_bytes(&bytes, &opts).unwrap_or_else(|e| {
                    panic!(
                        "import_pdf_bytes ({profile:?}) failed on {}: {e}",
                        row.rel_path
                    )
                });
                let paint =
                    layout_document_to_paint_document(&imported.document, RenderProfile::Print);
                assert!(
                    !paint.pages.is_empty(),
                    "imported PDF {} ({profile:?}) produced 0 pages",
                    row.rel_path
                );
                let svgs = render_paint_document_to_svg(&paint);
                assert!(
                    !svgs.is_empty() && svgs[0].contains("<svg"),
                    "SVG missing <svg tag for {}",
                    row.rel_path
                );
            }
            checked_valid += 1;
            continue;
        }

        let doc = parse_bytes_with_limits(&bytes, None, &limits)
            .unwrap_or_else(|e| panic!("failed to parse valid fixture {}: {e}", row.rel_path));
        assert!(
            !doc_plain_text(&doc).trim().is_empty(),
            "parsed valid fixture {} had empty plain_text",
            row.rel_path
        );

        if row.category != "hwp3" {
            let val_report = validate_document(&doc, &ValidationProfile::default_structural());
            assert!(
                val_report.valid,
                "structural validation failed for {}: {:?}",
                row.rel_path, val_report.findings
            );
        }

        let paint = layout_document_to_paint_document(&doc, RenderProfile::Print);
        assert!(
            !paint.pages.is_empty(),
            "layout produced 0 pages for {}",
            row.rel_path
        );

        if row.rel_path.contains("multipage_report.") {
            assert!(
                (4..=6).contains(&paint.pages.len()),
                "multipage_report {} expected 4..=6 pages, got {}",
                row.rel_path,
                paint.pages.len()
            );
        }

        let svgs = render_paint_document_to_svg(&paint);
        assert!(
            !svgs.is_empty() && svgs[0].contains("<svg"),
            "invalid SVG output for {}",
            row.rel_path
        );

        let png = render_paint_page_to_png(&paint.pages[0], &paint.resources, 96.0)
            .unwrap_or_else(|e| panic!("PNG render failed for {}: {e}", row.rel_path));
        assert!(
            png.starts_with(b"\x89PNG\r\n\x1a\n"),
            "invalid PNG header for {}",
            row.rel_path
        );

        // Deterministic PDF export: two runs must be byte-for-byte identical.
        let pdf_a = render_paint_document_to_pdf(&paint, &PdfRenderOptions::default())
            .unwrap_or_else(|e| panic!("PDF export A failed for {}: {e}", row.rel_path));
        let pdf_b = render_paint_document_to_pdf(&paint, &PdfRenderOptions::default())
            .unwrap_or_else(|e| panic!("PDF export B failed for {}: {e}", row.rel_path));
        assert!(
            pdf_a.starts_with(b"%PDF-"),
            "invalid PDF header for {}",
            row.rel_path
        );
        assert_eq!(
            pdf_a, pdf_b,
            "non-deterministic PDF export for {}",
            row.rel_path
        );

        checked_valid += 1;
    }

    assert!(
        checked_valid >= 11,
        "expected >= 11 unencrypted valid fixtures checked, got {checked_valid}"
    );
}

#[test]
fn valid_hwp5_hwpx_pairs_visual_parity_under_2_percent() {
    let Some(root) = corpus_root_or_skip() else {
        return;
    };
    let rows = load_manifest(&root);

    let mut pairs: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|r| r.rel_path.starts_with("valid/") && !r.rel_path.contains("encrypted_"))
    {
        if let Some(stem) = row.rel_path.strip_suffix(".hwp") {
            pairs.entry(stem.to_string()).or_default().0 = Some(row.rel_path.clone());
        } else if let Some(stem) = row.rel_path.strip_suffix(".hwpx") {
            pairs.entry(stem.to_string()).or_default().1 = Some(row.rel_path.clone());
        }
    }

    let limits = ParseLimits::standard();
    let mut compared = 0usize;

    for (stem, (hwp_opt, hwpx_opt)) in pairs {
        let (Some(hwp_rel), Some(hwpx_rel)) = (hwp_opt, hwpx_opt) else {
            continue;
        };
        let hwp_bytes = fs::read(root.join(&hwp_rel)).expect("read hwp pair");
        let hwpx_bytes = fs::read(root.join(&hwpx_rel)).expect("read hwpx pair");

        let hwp_doc = parse_bytes_with_limits(&hwp_bytes, None, &limits).expect("parse hwp pair");
        let hwpx_doc =
            parse_bytes_with_limits(&hwpx_bytes, None, &limits).expect("parse hwpx pair");

        let hwp_paint = layout_document_to_paint_document(&hwp_doc, RenderProfile::Print);
        let hwpx_paint = layout_document_to_paint_document(&hwpx_doc, RenderProfile::Print);
        assert!(!hwp_paint.pages.is_empty() && !hwpx_paint.pages.is_empty());
        assert_eq!(
            hwp_paint.pages.len(),
            hwpx_paint.pages.len(),
            "pair {stem}: HWP5 page count ({}) != HWPX page count ({})",
            hwp_paint.pages.len(),
            hwpx_paint.pages.len()
        );

        for p_idx in 0..hwp_paint.pages.len() {
            let png_hwp =
                render_paint_page_to_png(&hwp_paint.pages[p_idx], &hwp_paint.resources, 96.0)
                    .expect("render hwp png");
            let png_hwpx =
                render_paint_page_to_png(&hwpx_paint.pages[p_idx], &hwpx_paint.resources, 96.0)
                    .expect("render hwpx png");

            let diff = compare_png_bytes_local(&png_hwp, &png_hwpx);
            eprintln!(
                "  pair {stem} p{p_idx}/{}: mismatch={:.3}% ssim={:.4}",
                hwp_paint.pages.len(),
                diff.mismatch_percent,
                diff.ssim_approx
            );
            assert!(
                diff.mismatch_percent <= VISUAL_DIFF_THRESHOLD_PERCENT,
                "HWP5 <-> HWPX visual mismatch for {stem} page {p_idx} was {:.3}% (limit <= {VISUAL_DIFF_THRESHOLD_PERCENT:.1}%)",
                diff.mismatch_percent
            );
        }
        compared += 1;
    }

    assert!(
        compared >= 3,
        "expected >= 3 HWP5 <-> HWPX pairs compared, got {compared}"
    );
}

#[test]
fn encrypted_fixtures_require_password_and_decrypt_with_123456() {
    let Some(root) = corpus_root_or_skip() else {
        return;
    };
    let limits = ParseLimits::standard();
    let encrypted_cases = [
        ("valid/encrypted_hwp5.hwp", "EncryptVersion=4"),
        ("valid/encrypted_hwpx.hwpx", "ODF 1.2"),
    ];

    for (rel_path, expected_snippet) in encrypted_cases {
        let bytes = fs::read(root.join(rel_path))
            .unwrap_or_else(|e| panic!("failed to read {rel_path}: {e}"));

        // 1. Missing password must return graceful password-required error (exit code 3).
        let err_missing = parse_bytes_with_limits(&bytes, None, &limits)
            .expect_err("encrypted fixture without password must return Err");
        assert!(
            err_missing.is_password_required(),
            "expected password-required error for {rel_path}, got: {err_missing}"
        );
        assert_eq!(
            err_missing.exit_code(),
            3,
            "expected exit code 3 for password-required error on {rel_path}"
        );

        // 2. Wrong password must return Err.
        assert!(
            parse_bytes_with_limits(&bytes, Some("wrong-999999"), &limits).is_err(),
            "wrong password must fail on {rel_path}"
        );

        // 3. Correct password "123456" must decrypt cleanly and render.
        let doc =
            parse_bytes_with_limits(&bytes, Some(FIXTURE_PASSWORD), &limits).unwrap_or_else(|e| {
                panic!("failed to decrypt {rel_path} with {FIXTURE_PASSWORD}: {e}")
            });
        let text = doc_plain_text(&doc);
        assert!(
            text.contains(expected_snippet),
            "decrypted {rel_path} missing expected snippet '{expected_snippet}', got: {text}"
        );
        let paint = layout_document_to_paint_document(&doc, RenderProfile::Print);
        assert!(!paint.pages.is_empty());
        let svgs = render_paint_document_to_svg(&paint);
        assert!(!svgs.is_empty() && svgs[0].contains("<svg"));
    }
}

#[test]
fn malformed_fixtures_fail_closed_without_panic() {
    let Some(root) = corpus_root_or_skip() else {
        return;
    };
    let rows = load_manifest(&root);
    let limits = ParseLimits::standard();
    let malformed_rows: Vec<&ManifestRow> = rows
        .iter()
        .filter(|r| r.rel_path.starts_with("malformed/"))
        .collect();
    assert!(
        malformed_rows.len() >= 6,
        "expected >= 6 malformed fixtures, found {}",
        malformed_rows.len()
    );

    for row in malformed_rows {
        let bytes = fs::read(root.join(&row.rel_path))
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", row.rel_path));

        if row.rel_path.ends_with(".pdf") {
            let err = import_pdf_bytes(&bytes, &PdfImportOptions::default())
                .expect_err("malformed PDF must fail closed with Err");
            assert_eq!(
                err.exit_code(),
                4,
                "expected exit code 4 for malformed PDF {}, got {} ({err})",
                row.rel_path,
                err.exit_code()
            );
            continue;
        }

        let err = parse_bytes_with_limits(&bytes, None, &limits)
            .expect_err("malformed fixture must fail closed with Err");
        if row.rel_path.ends_with("deflate_bomb_tiny.hwpx") {
            assert!(
                err.is_limit_exceeded(),
                "deflate_bomb_tiny.hwpx must return LimitExceeded, got: {err}"
            );
            assert_eq!(err.exit_code(), 4);
        } else if row.rel_path.ends_with("xxe_doctype.hml") {
            assert!(
                err.is_invalid_format(),
                "xxe_doctype.hml must return InvalidFormat, got: {err}"
            );
        }
    }
}

#[test]
fn external_permissive_corpus_parse_validate_render_and_roundtrip() {
    let Some(root) = corpus_root_or_skip() else {
        return;
    };
    let rows = load_manifest(&root);
    let external_rows: Vec<&ManifestRow> = rows
        .iter()
        .filter(|r| r.rel_path.starts_with("external/"))
        .collect();
    assert!(
        external_rows.len() >= MIN_EXTERNAL_CORPUS_COUNT,
        "expected >= {MIN_EXTERNAL_CORPUS_COUNT} external permissive fixtures, found {}",
        external_rows.len()
    );

    let limits = ParseLimits::standard();
    for row in external_rows {
        assert!(
            row.source.starts_with("github:") && row.source.contains('@'),
            "external fixture {} must pin github:<repo>@<sha>:<path>, got {}",
            row.rel_path,
            row.source
        );
        let bytes = fs::read(root.join(&row.rel_path))
            .unwrap_or_else(|e| panic!("failed to read external fixture {}: {e}", row.rel_path));
        let doc = parse_bytes_with_limits(&bytes, None, &limits)
            .unwrap_or_else(|e| panic!("failed to parse external fixture {}: {e}", row.rel_path));
        assert!(
            !doc.sections.is_empty(),
            "external fixture {} parsed with 0 sections",
            row.rel_path
        );

        // Run structural validator (must succeed cleanly without panic) and text extraction.
        let _val_report = validate_document(&doc, &ValidationProfile::default_structural());
        let _extracted = doc_plain_text(&doc);

        let paint = layout_document_to_paint_document(&doc, RenderProfile::Print);
        assert!(
            !paint.pages.is_empty(),
            "external fixture {} laid out to 0 pages",
            row.rel_path
        );
        let svgs = render_paint_document_to_svg(&paint);
        assert!(
            !svgs.is_empty() && svgs[0].contains("<svg"),
            "invalid SVG output for external fixture {}",
            row.rel_path
        );
        let png = render_paint_page_to_png(&paint.pages[0], &paint.resources, 96.0)
            .unwrap_or_else(|e| panic!("PNG render failed for external {}: {e}", row.rel_path));
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let pdf_a = render_paint_document_to_pdf(&paint, &PdfRenderOptions::default())
            .unwrap_or_else(|e| panic!("PDF A failed for external {}: {e}", row.rel_path));
        let pdf_b = render_paint_document_to_pdf(&paint, &PdfRenderOptions::default())
            .unwrap_or_else(|e| panic!("PDF B failed for external {}: {e}", row.rel_path));
        assert!(pdf_a.starts_with(b"%PDF-"));
        assert_eq!(
            pdf_a, pdf_b,
            "non-deterministic PDF export on external fixture {}",
            row.rel_path
        );

        // Cross-format round-trip: HWP5 -> HWPX -> parse, or HWPX -> HWP5 -> parse.
        let target_fmt = if row.category == "hwp5" {
            hwp2x::SerializeFormat::Hwpx
        } else {
            hwp2x::SerializeFormat::Hwp5
        };
        let converted = hwp2x::serialize_document(
            &doc,
            &hwp2x::SerializeOptions::for_format(target_fmt).with_allow_lossy(true),
        )
        .unwrap_or_else(|e| panic!("round-trip serialize failed for {}: {e}", row.rel_path));
        let reopened = parse_bytes_with_limits(&converted, None, &limits)
            .unwrap_or_else(|e| panic!("round-trip reparse failed for {}: {e}", row.rel_path));
        assert!(!reopened.sections.is_empty());
    }
}

#[test]
fn hwpx_lossless_serialization_does_not_duplicate_tables_equations_or_fields() {
    let Some(root) = corpus_root_or_skip() else {
        return;
    };
    let limits = ParseLimits::standard();
    for (rel, expected_tables, expected_equations) in [
        ("valid/sample_demo.hwp", 1usize, 1usize),
        ("valid/multipage_report.hwp", 5usize, 0usize),
        ("valid/typography_math.hwp", 0usize, 2usize),
    ] {
        let hwp_bytes = fs::read(root.join(rel)).expect("read hwp");
        let parsed = parse_bytes_with_limits(&hwp_bytes, None, &limits).expect("parse hwp");
        let lossless = hwp2x::DocumentLossless::from_document(parsed);
        let hwpx_bytes = hwp2x::serialize_document_lossless(
            &lossless,
            &hwp2x::SerializeOptions::for_format(hwp2x::SerializeFormat::Hwpx),
        )
        .expect("serialize lossless hwpx");
        let reparsed = parse_bytes_with_limits(&hwpx_bytes, None, &limits).expect("reparse hwpx");

        let mut tables = 0usize;
        let mut equations = 0usize;
        for sec in &reparsed.sections {
            for para in &sec.paragraphs {
                for run in &para.runs {
                    if let Some(ctrl) = &run.control {
                        match ctrl {
                            hwp2x::model::InlineControl::Table(_) => tables += 1,
                            hwp2x::model::InlineControl::Equation(_) => equations += 1,
                            _ => {}
                        }
                    }
                }
            }
        }
        assert_eq!(
            tables, expected_tables,
            "duplicate table regression on {rel}"
        );
        assert_eq!(
            equations, expected_equations,
            "duplicate equation regression on {rel}"
        );
    }
}
