//! Tracked sample corpus integrity, round-trip, visual parity, decryption, and fail-closed suite.
//!
//! Loads fixtures dynamically via `std::fs::read` (never `include_bytes!`) so `fixtures/`
//! remains excluded from the published `.crate` tarball. If the tracked corpus directory is
//! absent (for example inside `cargo package` verification), tests skip cleanly unless
//! `HWP2X_REQUIRE_CORPUS=1` is set in the environment, in which case they fail closed.

use hwp2x::parser::hwp5::crypto::sha256;
use hwp2x::renderer::layout::RenderProfile;
use hwp2x::{
    ImportProfile, ParseLimits, PdfImportOptions, PdfRenderOptions, ValidationProfile,
    compare_png_bytes, import_pdf_bytes, layout_document_to_paint_document,
    parse_bytes_with_limits, render_paint_document_to_pdf, render_paint_document_to_svg,
    render_paint_page_to_png, validate_document,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const MANIFEST_HEADER: &str = "rel_path\tsize_bytes\tsha256\tsource\tlicense\tcategory";
const FIXTURE_PASSWORD: &str = "123456";
const MAX_CORPUS_BYTES: usize = 1024 * 1024;
const MIN_CORPUS_COUNT: usize = 19;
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

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha256(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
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
        "tracked corpus total size ({total_bytes} bytes) exceeds 1 MiB ceiling"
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

        let png_hwp = render_paint_page_to_png(&hwp_paint.pages[0], &hwp_paint.resources, 96.0)
            .expect("render hwp png");
        let png_hwpx = render_paint_page_to_png(&hwpx_paint.pages[0], &hwpx_paint.resources, 96.0)
            .expect("render hwpx png");

        let diff = compare_png_bytes(&png_hwp, &png_hwpx, None).expect("compare_png_bytes");
        eprintln!(
            "  pair {stem}: hwp_pages={} hwpx_pages={} mismatch={:.3}% ssim={:.4}",
            hwp_paint.pages.len(),
            hwpx_paint.pages.len(),
            diff.mismatch_percent,
            diff.ssim_approx
        );
        assert!(
            diff.mismatch_percent <= VISUAL_DIFF_THRESHOLD_PERCENT,
            "HWP5 <-> HWPX visual mismatch for {stem} was {:.3}% (limit <= {VISUAL_DIFF_THRESHOLD_PERCENT:.1}%)",
            diff.mismatch_percent
        );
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
