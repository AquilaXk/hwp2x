//! Accessibility Validation Suite (WCAG 2.1 AA / KWCAG 2.2 — `A11Y-001`..`A11Y-007`).
//!
//! Rules:
//! - `A11Y-001`: Missing alt-text or caption on `PictureObject`, `ChartObject`, `ShapeObject`, `EmfObject`.
//! - `A11Y-002`: Skipped heading hierarchy levels (e.g., `H1 -> H3` without `H2`).
//! - `A11Y-003`: Tables missing marked header rows (`is_header`) or captions / deeply nested layout tables.
//! - `A11Y-004`: WCAG 2.1 AA relative-luminance text contrast ratio (`< 4.5:1` normal, `< 3.0:1` large text).
//! - `A11Y-005`: Unreadable micro-font (`< 6.0pt`).
//! - `A11Y-006`: Missing document title or language metadata.
//! - `A11Y-007`: Ambiguous hyperlink text (`"여기"`, `"click here"`, raw URLs, empty text).

use crate::model::{
    Document, DocumentLossless, FieldKind, HeadingKind, InlineControl, Paragraph, Table,
};
use crate::units::ColorRef;
use crate::validator::{Severity, ValidationFinding, ValidationProfile};

/// Converts an 8-bit sRGB channel (`0..=255`) to linear light per WCAG 2.1 / IEC 61966-2-1.
#[inline]
pub fn srgb_channel_to_linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Computes WCAG 2.1 relative luminance `L` in `[0.0, 1.0]` for `color`.
#[inline]
pub fn relative_luminance(color: ColorRef) -> f64 {
    0.2126 * srgb_channel_to_linear(color.r)
        + 0.7152 * srgb_channel_to_linear(color.g)
        + 0.0722 * srgb_channel_to_linear(color.b)
}

/// Computes WCAG 2.1 contrast ratio `(L1 + 0.05) / (L2 + 0.05)` in `[1.0, 21.0]`.
#[inline]
pub fn contrast_ratio(fg: ColorRef, bg: ColorRef) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Returns `true` when text qualifies as WCAG 2.1 Large Text (`>= 18pt` regular OR `>= 14pt` bold).
#[inline]
pub fn is_wcag_aa_large_text(size_pt: f64, bold: bool) -> bool {
    size_pt >= 18.0 || (bold && size_pt >= 14.0)
}

/// Returns the minimum WCAG 2.1 AA contrast ratio required (`3.0` large text, `4.5` normal text).
#[inline]
pub fn wcag_aa_min_contrast(size_pt: f64, bold: bool) -> f64 {
    if is_wcag_aa_large_text(size_pt, bold) {
        3.0
    } else {
        4.5
    }
}

const MICRO_FONT_THRESHOLD_PT: f64 = 6.0;

const AMBIGUOUS_LINK_LABELS: &[&str] = &[
    "여기",
    "이곳",
    "클릭",
    "클릭하세요",
    "바로가기",
    "링크",
    "자세히",
    "자세히 보기",
    "더보기",
    "더 보기",
    "click",
    "click here",
    "here",
    "link",
    "more",
    "read more",
    "learn more",
    "this",
    "this link",
    "go",
];

pub fn run_a11y_rules(
    doc: &Document,
    _profile: &ValidationProfile,
    findings: &mut Vec<ValidationFinding>,
) {
    // A11Y-006: Document title & language metadata
    if doc.summary.title.trim().is_empty() {
        findings.push(ValidationFinding::new(
            "A11Y-006",
            Severity::Error,
            "document:summary",
            "Missing document title (WCAG 2.4.2 Page Titled)",
            Some("Set a descriptive DocumentSummary.title for screen readers".to_string()),
        ));
    }

    let has_lang_hint = has_language_metadata(doc);
    if !has_lang_hint {
        findings.push(ValidationFinding::new(
            "A11Y-006",
            Severity::Warning,
            "document:language",
            "Document lacks identifiable primary language metadata (WCAG 3.1.1 Language of Page)",
            Some(
                "Specify document language metadata (e.g. lang=ko or lang=en) and standard scripts"
                    .to_string(),
            ),
        ));
    }

    // Track outline heading progression across sections (A11Y-002)
    let mut prev_heading_level: Option<u8> = None;

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        let sec_loc = format!("s{s_idx}");
        let mut prev_para_text = String::new();

        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let p_loc = format!("{sec_loc}:pi={p_idx}");
            let ps = doc.doc_info.para_shape(para.para_shape_id);

            // A11Y-002: Heading hierarchy check
            if ps.heading_kind == HeadingKind::Outline && !para.plain_text().trim().is_empty() {
                let cur_level = ps.heading_level;
                match prev_heading_level {
                    None => {
                        // Allow either 0-based (0=H1) or 1-based (1=H1) starting level; flag >= 2
                        if cur_level >= 2 {
                            findings.push(ValidationFinding::new(
                                "A11Y-002",
                                Severity::Warning,
                                &p_loc,
                                format!(
                                    "First document heading starts at deep level {cur_level} without a top-level heading"
                                ),
                                Some("Start document outline hierarchy at Heading Level 1".to_string()),
                            ));
                        }
                    }
                    Some(prev) => {
                        if cur_level > prev.saturating_add(1) {
                            findings.push(ValidationFinding::new(
                                "A11Y-002",
                                Severity::Error,
                                &p_loc,
                                format!(
                                    "Skipped heading hierarchy level: jumped from level {prev} directly to level {cur_level}"
                                ),
                                Some(format!(
                                    "Insert an intermediate level {} heading or change this heading to level {}",
                                    prev + 1,
                                    prev + 1
                                )),
                            ));
                        }
                    }
                }
                prev_heading_level = Some(cur_level);
            }

            check_a11y_para(
                doc,
                para,
                &p_loc,
                ColorRef::WHITE,
                0,
                &prev_para_text,
                findings,
            );

            let cur_txt = para.plain_text();
            if !cur_txt.trim().is_empty() {
                prev_para_text = cur_txt;
            }
        }
    }
}

fn has_language_metadata(doc: &Document) -> bool {
    let meta_blob = format!("{} {}", doc.summary.subject, doc.summary.keywords).to_lowercase();
    if meta_blob.contains("lang=")
        || meta_blob.contains("ko-kr")
        || meta_blob.contains("en-us")
        || meta_blob.contains("korean")
        || meta_blob.contains("한국어")
    {
        return true;
    }
    // Check whether the document contains identifiable Hangul or Latin text + valid font declarations
    let mut has_script_chars = false;
    'outer: for sec in &doc.sections {
        for p in &sec.paragraphs {
            for ch in p.plain_text().chars() {
                if ch.is_alphabetic() {
                    has_script_chars = true;
                    break 'outer;
                }
            }
        }
    }
    has_script_chars && !doc.doc_info.fonts.is_empty()
}

fn check_a11y_para(
    doc: &Document,
    para: &Paragraph,
    loc: &str,
    inherited_bg: ColorRef,
    table_depth: usize,
    prev_para_text: &str,
    findings: &mut Vec<ValidationFinding>,
) {
    let ps = doc.doc_info.para_shape(para.para_shape_id);
    let para_bg = if ps.border_fill_id != 0 {
        doc.doc_info
            .border_fill(ps.border_fill_id)
            .background_color
            .unwrap_or(inherited_bg)
    } else {
        inherited_bg
    };

    for (r_idx, run) in para.runs.iter().enumerate() {
        let run_loc = format!("{loc}:run={r_idx}");

        // A11Y-004 (contrast) & A11Y-005 (micro-font) on visible text runs
        if !run.text.trim().is_empty() {
            let cs = doc.doc_info.char_shape(run.char_shape_id);
            let size_pt = cs.base_size.to_pt();

            if size_pt > 0.0 && size_pt < MICRO_FONT_THRESHOLD_PT {
                findings.push(ValidationFinding::new(
                    "A11Y-005",
                    Severity::Error,
                    &run_loc,
                    format!(
                        "Unreadable micro-font size ({size_pt:.1}pt < {MICRO_FONT_THRESHOLD_PT:.1}pt minimum)"
                    ),
                    Some("Increase text size to at least 9pt~10pt for legibility".to_string()),
                ));
            }

            let fg = cs.text_color;
            let bg = cs.shade_color.unwrap_or(para_bg);
            let ratio = contrast_ratio(fg, bg);
            let min_ratio = wcag_aa_min_contrast(size_pt, cs.bold);
            if ratio + 1e-6 < min_ratio {
                let kind = if is_wcag_aa_large_text(size_pt, cs.bold) {
                    "large text"
                } else {
                    "normal text"
                };
                findings.push(ValidationFinding::new(
                    "A11Y-004",
                    Severity::Error,
                    &run_loc,
                    format!(
                        "Insufficient WCAG 2.1 AA contrast ratio {ratio:.2}:1 for {kind} ({size_pt:.1}pt, required >= {min_ratio:.1}:1; fg=#{:02X}{:02X}{:02X} on bg=#{:02X}{:02X}{:02X})",
                        fg.r, fg.g, fg.b, bg.r, bg.g, bg.b
                    ),
                    Some(format!(
                        "Darken foreground or lighten background to achieve >= {min_ratio:.1}:1 contrast"
                    )),
                ));
            }
        }

        match &run.control {
            Some(InlineControl::Picture(pic)) => {
                if pic.alt_text.trim().is_empty() {
                    findings.push(ValidationFinding::new(
                        "A11Y-001",
                        Severity::Error,
                        &run_loc,
                        format!(
                            "Picture (bin_item_id={}) is missing alternative text (WCAG 1.1.1)",
                            pic.bin_item_id
                        ),
                        Some(
                            "Provide descriptive alt_text summarizing the image content"
                                .to_string(),
                        ),
                    ));
                }
            }
            Some(InlineControl::Chart(chart)) => {
                if chart.title.trim().is_empty() {
                    findings.push(ValidationFinding::new(
                        "A11Y-001",
                        Severity::Error,
                        &run_loc,
                        "Chart object is missing a title/caption (WCAG 1.1.1)",
                        Some(
                            "Set a descriptive ChartObject.title or attach a data summary caption"
                                .to_string(),
                        ),
                    ));
                }
            }
            Some(InlineControl::Shape(sh)) => {
                let has_text = sh
                    .paragraphs
                    .iter()
                    .any(|p| !p.plain_text().trim().is_empty());
                if !has_text {
                    findings.push(ValidationFinding::new(
                        "A11Y-001",
                        Severity::Warning,
                        &run_loc,
                        format!(
                            "Shape ({:?}) lacks descriptive text or caption",
                            sh.kind
                        ),
                        Some("Add descriptive text inside the shape or mark decorative shapes with context".to_string()),
                    ));
                }
                let sh_bg = sh.fill_color.unwrap_or(para_bg);
                for (spi, sp) in sh.paragraphs.iter().enumerate() {
                    check_a11y_para(
                        doc,
                        sp,
                        &format!("{run_loc}:shape:p{spi}"),
                        sh_bg,
                        table_depth,
                        "",
                        findings,
                    );
                }
            }
            Some(InlineControl::Emf(emf)) => {
                findings.push(ValidationFinding::new(
                    "A11Y-001",
                    Severity::Warning,
                    &run_loc,
                    format!(
                        "Vector EMF object (bin_item_id={}) has no attached alt-text description",
                        emf.bin_item_id
                    ),
                    Some(
                        "Provide a text caption or convert to PictureObject with alt_text"
                            .to_string(),
                    ),
                ));
            }
            Some(InlineControl::Field(f)) if f.kind == FieldKind::Hyperlink => {
                let label = f.text.trim();
                let label_lower = label.to_lowercase();
                if label.is_empty() {
                    findings.push(ValidationFinding::new(
                        "A11Y-007",
                        Severity::Error,
                        &run_loc,
                        "Hyperlink has empty link text (WCAG 2.4.4 Link Purpose)",
                        Some(
                            "Provide meaningful descriptive text explaining the link destination"
                                .to_string(),
                        ),
                    ));
                } else if AMBIGUOUS_LINK_LABELS.contains(&label_lower.as_str()) {
                    findings.push(ValidationFinding::new(
                        "A11Y-007",
                        Severity::Warning,
                        &run_loc,
                        format!(
                            "Ambiguous hyperlink text {label:?} does not convey link purpose (WCAG 2.4.4)"
                        ),
                        Some("Replace generic text like '여기'/'click here' with descriptive destination text".to_string()),
                    ));
                } else if label_lower.starts_with("http://")
                    || label_lower.starts_with("https://")
                    || label_lower.starts_with("www.")
                    || label_lower.starts_with("mailto:")
                {
                    findings.push(ValidationFinding::new(
                        "A11Y-007",
                        Severity::Warning,
                        &run_loc,
                        format!(
                            "Hyperlink displays raw URL {label:?} instead of descriptive link text"
                        ),
                        Some(
                            "Use human-readable anchor text describing the target page".to_string(),
                        ),
                    ));
                }
            }
            Some(InlineControl::Table(tbl)) => {
                check_a11y_table(
                    doc,
                    tbl,
                    &format!("{loc}:tbl"),
                    table_depth,
                    prev_para_text,
                    findings,
                );
            }
            Some(InlineControl::TextBox(tb)) => {
                let tb_bg = if tb.border_fill_id != 0 {
                    doc.doc_info
                        .border_fill(tb.border_fill_id)
                        .background_color
                        .unwrap_or(para_bg)
                } else {
                    para_bg
                };
                for (tpi, tp) in tb.paragraphs.iter().enumerate() {
                    check_a11y_para(
                        doc,
                        tp,
                        &format!("{run_loc}:textbox:p{tpi}"),
                        tb_bg,
                        table_depth,
                        "",
                        findings,
                    );
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (fpi, fp) in fn_obj.paragraphs.iter().enumerate() {
                    check_a11y_para(
                        doc,
                        fp,
                        &format!("{run_loc}:footnote:p{fpi}"),
                        ColorRef::WHITE,
                        table_depth,
                        "",
                        findings,
                    );
                }
            }
            _ => {}
        }
    }
}

fn check_a11y_table(
    doc: &Document,
    tbl: &Table,
    tbl_loc: &str,
    table_depth: usize,
    prev_para_text: &str,
    findings: &mut Vec<ValidationFinding>,
) {
    // A11Y-003: Header row marking & deep table nesting & caption hint
    let has_header_cell = tbl.rows.iter().any(|r| r.cells.iter().any(|c| c.is_header));

    if tbl.rows.len() >= 2 && !has_header_cell {
        findings.push(ValidationFinding::new(
            "A11Y-003",
            Severity::Error,
            tbl_loc,
            format!(
                "Data table ({}x{}) has no header cells marked with is_header=true (WCAG 1.3.1)",
                tbl.row_count, tbl.col_count
            ),
            Some("Mark table header row/column cells with is_header=true".to_string()),
        ));
    }

    if table_depth >= 1 {
        findings.push(ValidationFinding::new(
            "A11Y-003",
            Severity::Warning,
            tbl_loc,
            format!(
                "Nested table (depth={}) degrades screen-reader navigation",
                table_depth + 1
            ),
            Some(
                "Flatten nested layout tables into linear paragraphs or simple data tables"
                    .to_string(),
            ),
        ));
    }

    let prev_lower = prev_para_text.to_lowercase();
    let has_caption_hint = prev_lower.contains("표")
        || prev_lower.contains("table")
        || prev_lower.contains("<표")
        || prev_lower.contains("[표");
    if tbl.rows.len() >= 2 && !has_caption_hint && table_depth == 0 {
        findings.push(ValidationFinding::new(
            "A11Y-003",
            Severity::Info,
            tbl_loc,
            "Table has no preceding caption or summary label",
            Some(
                "Add a concise table caption (e.g., '<표 1> ...') immediately above the table"
                    .to_string(),
            ),
        ));
    }

    for (ri, row) in tbl.rows.iter().enumerate() {
        for (ci, cell) in row.cells.iter().enumerate() {
            let cell_bg = if cell.border_fill_id != 0 {
                doc.doc_info
                    .border_fill(cell.border_fill_id)
                    .background_color
                    .unwrap_or(ColorRef::WHITE)
            } else {
                ColorRef::WHITE
            };
            for (cpi, cp) in cell.paragraphs.iter().enumerate() {
                check_a11y_para(
                    doc,
                    cp,
                    &format!("{tbl_loc}:r{ri}c{ci}:p{cpi}"),
                    cell_bg,
                    table_depth + 1,
                    "",
                    findings,
                );
            }
        }
    }
}

/// Additional A11Y checks on lossless metadata (e.g. `RichStyleDef.lang_id` and `RichTable.caption`).
pub fn run_a11y_lossless_rules(lossless: &DocumentLossless, findings: &mut Vec<ValidationFinding>) {
    if !lossless.doc_info_ext.rich_styles.is_empty()
        && lossless
            .doc_info_ext
            .rich_styles
            .iter()
            .all(|s| s.lang_id <= 0)
    {
        findings.push(ValidationFinding::new(
            "A11Y-006",
            Severity::Warning,
            "docinfo:richStyles",
            "All RichStyleDef entries lack a valid language ID (lang_id <= 0)",
            Some(
                "Set lang_id (e.g. 1042 for Korean, 1033 for English) on document styles"
                    .to_string(),
            ),
        ));
    }
}
