//! Korean Public-Official Document Validation Suite (`GOV-001`..`GOV-009`).
//!
//! Enforces 공공기관 공문서 standards:
//! - `GOV-001`: A4 standard paper dimensions (`210mm x 297mm`) & safe printable margins.
//! - `GOV-002`: Body font family consistency & standard policy (font sprawl / body size).
//! - `GOV-003`: Print-safety — unresolved `ClickHere` template placeholders.
//! - `GOV-004`: Print-safety — unaccepted track changes, hidden comments, memos, scripts,
//!   and hidden white-on-white text.
//! - `GOV-005`: Missing document metadata (`title` / `author`).
//! - `GOV-006`: Empty stub tables & multi-page table header repeat (`repeat_header` / `is_header`).
//! - `GOV-007`: Orphan headings (heading with no following body content).
//! - `GOV-008`: Non-embedded / externally linked `BinData` warnings.
//! - `GOV-009`: Distribution / encryption / DRM compliance checks.

use crate::model::{
    BinDataType, Document, DocumentLossless, FieldKind, FileHeader, HeadingKind, InlineControl,
    Paragraph, RichInlineControl, Table,
};
use crate::units::ColorRef;
use crate::validator::{Severity, ValidationFinding, ValidationProfile};
use std::collections::{HashMap, HashSet};

/// Approved Korean public-official font families (공문서 표준 권장 서체).
pub const APPROVED_GOV_FONTS: &[&str] = &[
    "함초롬바탕",
    "함초롬돋움",
    "맑은 고딕",
    "휴먼명조",
    "신명조",
    "바탕",
    "돋움",
    "굴림",
    "나눔고딕",
    "나눔명조",
    "Noto Sans KR",
    "Noto Serif KR",
];

const A4_WIDTH_MM: f64 = 210.0;
const A4_HEIGHT_MM: f64 = 297.0;
const A4_TOLERANCE_MM: f64 = 2.0;
const MIN_SAFE_MARGIN_MM: f64 = 10.0;
const MAX_SAFE_MARGIN_MM: f64 = 60.0;

pub fn run_gov_rules(
    doc: &Document,
    _profile: &ValidationProfile,
    findings: &mut Vec<ValidationFinding>,
) {
    // GOV-005: Document metadata (title / author)
    if doc.summary.title.trim().is_empty() {
        findings.push(ValidationFinding::new(
            "GOV-005",
            Severity::Warning,
            "document:summary",
            "Document metadata 'title' is empty",
            Some("Populate DocumentSummary.title with the official document title".to_string()),
        ));
    }
    if doc.summary.author.trim().is_empty() {
        findings.push(ValidationFinding::new(
            "GOV-005",
            Severity::Warning,
            "document:summary",
            "Document metadata 'author' is empty",
            Some(
                "Populate DocumentSummary.author with the issuing department or author".to_string(),
            ),
        ));
    }

    // GOV-008: Non-embedded / external linked BinData warnings
    for bin in &doc.doc_info.bin_data {
        let lower_name = bin.name.to_lowercase();
        let looks_external = lower_name.starts_with("http://")
            || lower_name.starts_with("https://")
            || lower_name.starts_with("file://")
            || lower_name.starts_with("\\\\")
            || (lower_name.len() >= 3
                && lower_name.as_bytes()[0].is_ascii_alphabetic()
                && lower_name.as_bytes()[1] == b':'
                && (lower_name.as_bytes()[2] == b'\\' || lower_name.as_bytes()[2] == b'/'));
        if looks_external || bin.data.is_empty() {
            findings.push(ValidationFinding::new(
                "GOV-008",
                Severity::Warning,
                format!("docinfo:binData={}", bin.id),
                format!(
                    "BinData item '{}' (id={}) is external or has no embedded bytes",
                    bin.name, bin.id
                ),
                Some(
                    "Embed all external images/assets inside the document for archival portability"
                        .to_string(),
                ),
            ));
        }
    }

    // GOV-009: Unsupported encryption / DRM / script notices on canonical Document
    for elem in &doc.unsupported_elements {
        let lower = elem.to_lowercase();
        if lower.contains("encrypt")
            || lower.contains("drm")
            || lower.contains("distribution")
            || lower.contains("script")
        {
            findings.push(ValidationFinding::new(
                "GOV-009",
                Severity::Warning,
                "document",
                format!("Security/distribution restriction detected: {elem}"),
                Some(
                    "Remove DRM/scripts or verify distribution policy before public archival"
                        .to_string(),
                ),
            ));
        }
    }

    // Track body font families & body font sizes for GOV-002 consistency check
    let mut body_font_families: HashSet<String> = HashSet::new();
    let mut body_size_counts: HashMap<i32, usize> = HashMap::new();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        let sec_loc = format!("s{s_idx}");

        // GOV-001: A4 standard dimensions & safe margins
        let w_mm = sec.page_def.width.to_mm();
        let h_mm = sec.page_def.height.to_mm();
        let is_a4_portrait = (w_mm - A4_WIDTH_MM).abs() <= A4_TOLERANCE_MM
            && (h_mm - A4_HEIGHT_MM).abs() <= A4_TOLERANCE_MM;
        let is_a4_landscape = (w_mm - A4_HEIGHT_MM).abs() <= A4_TOLERANCE_MM
            && (h_mm - A4_WIDTH_MM).abs() <= A4_TOLERANCE_MM;
        if !is_a4_portrait && !is_a4_landscape {
            findings.push(ValidationFinding::new(
                "GOV-001",
                Severity::Warning,
                format!("{sec_loc}:pageDef"),
                format!(
                    "Page size ({w_mm:.1}mm x {h_mm:.1}mm) does not match standard A4 (210mm x 297mm)"
                ),
                Some("Set section page dimensions to A4 (210mm x 297mm)".to_string()),
            ));
        }

        let m = &sec.page_def.margins;
        let margins_mm = [
            ("left", m.left.to_mm()),
            ("right", m.right.to_mm()),
            ("top", m.top.to_mm()),
            ("bottom", m.bottom.to_mm()),
        ];
        for (side, val_mm) in margins_mm {
            if val_mm < MIN_SAFE_MARGIN_MM {
                findings.push(ValidationFinding::new(
                    "GOV-001",
                    Severity::Warning,
                    format!("{sec_loc}:pageDef"),
                    format!(
                        "Page {side} margin ({val_mm:.1}mm) is narrower than safe print minimum ({MIN_SAFE_MARGIN_MM:.0}mm)"
                    ),
                    Some(format!(
                        "Increase {side} margin to at least {MIN_SAFE_MARGIN_MM:.0}mm (standard 공문서: 20~30mm)"
                    )),
                ));
            } else if val_mm > MAX_SAFE_MARGIN_MM {
                findings.push(ValidationFinding::new(
                    "GOV-001",
                    Severity::Warning,
                    format!("{sec_loc}:pageDef"),
                    format!(
                        "Page {side} margin ({val_mm:.1}mm) exceeds recommended maximum ({MAX_SAFE_MARGIN_MM:.0}mm)"
                    ),
                    Some(format!("Reduce {side} margin to standard range (15~30mm)")),
                ));
            }
        }

        // GOV-007: Orphan headings check within section
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let ps = doc.doc_info.para_shape(para.para_shape_id);
            let is_heading =
                ps.heading_kind == HeadingKind::Outline && !para.plain_text().trim().is_empty();
            if is_heading {
                let next_meaningful = sec.paragraphs[p_idx + 1..]
                    .iter()
                    .find(|np| !np.plain_text().trim().is_empty() || np.tables().next().is_some());
                match next_meaningful {
                    None => {
                        findings.push(ValidationFinding::new(
                            "GOV-007",
                            Severity::Warning,
                            format!("{sec_loc}:pi={p_idx}"),
                            format!(
                                "Orphan heading {:?} has no following body content in section {s_idx}",
                                para.plain_text().trim()
                            ),
                            Some("Add body content under this heading or remove the empty heading".to_string()),
                        ));
                    }
                    Some(np) => {
                        let next_ps = doc.doc_info.para_shape(np.para_shape_id);
                        if next_ps.heading_kind == HeadingKind::Outline
                            && next_ps.heading_level <= ps.heading_level
                        {
                            findings.push(ValidationFinding::new(
                                "GOV-007",
                                Severity::Warning,
                                format!("{sec_loc}:pi={p_idx}"),
                                format!(
                                    "Orphan heading {:?} is immediately followed by another heading with no body content",
                                    para.plain_text().trim()
                                ),
                                Some("Add explanatory content beneath the heading".to_string()),
                            ));
                        }
                    }
                }
            }

            // Collect body font & size consistency + traverse controls
            if ps.heading_kind == HeadingKind::None {
                for run in &para.runs {
                    if !run.text.trim().is_empty() {
                        let cs = doc.doc_info.char_shape(run.char_shape_id);
                        body_font_families
                            .insert(doc.doc_info.font_name(cs.font_ids[0]).to_string());
                        let tenths = (cs.base_size.to_pt() * 10.0).round() as i32;
                        *body_size_counts.entry(tenths).or_insert(0) += 1;
                    }
                }
            }

            check_gov_para(
                doc,
                para,
                &format!("{sec_loc}:pi={p_idx}"),
                ColorRef::WHITE,
                findings,
            );
        }
    }

    // GOV-002: Font family sprawl & body font size policy
    if body_font_families.len() > 3 {
        let mut names: Vec<String> = body_font_families.into_iter().collect();
        names.sort();
        findings.push(ValidationFinding::new(
            "GOV-002",
            Severity::Warning,
            "document:typography",
            format!(
                "Inconsistent body typography: {} distinct font families used ({})",
                names.len(),
                names.join(", ")
            ),
            Some(
                "Standardize body text to 1-2 consistent Korean official font families".to_string(),
            ),
        ));
    }

    if let Some((&dom_tenths, _)) = body_size_counts.iter().max_by_key(|(_, cnt)| *cnt) {
        let dom_pt = f64::from(dom_tenths) / 10.0;
        if !(9.0..=15.0).contains(&dom_pt) {
            findings.push(ValidationFinding::new(
                "GOV-002",
                Severity::Warning,
                "document:typography",
                format!(
                    "Dominant body font size ({dom_pt:.1}pt) is outside public-official standard range (9pt~15pt)"
                ),
                Some("Use 10pt~13pt for standard body text in official Korean documents".to_string()),
            ));
        }
    }
}

fn check_gov_para(
    doc: &Document,
    para: &Paragraph,
    loc: &str,
    inherited_bg: ColorRef,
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

        // GOV-004: Hidden text check (foreground color == background color)
        if !run.text.trim().is_empty() {
            let cs = doc.doc_info.char_shape(run.char_shape_id);
            let bg = cs.shade_color.unwrap_or(para_bg);
            if cs.text_color == bg {
                findings.push(ValidationFinding::new(
                    "GOV-004",
                    Severity::Error,
                    &run_loc,
                    format!(
                        "Hidden text detected (foreground color #{:02X}{:02X}{:02X} matches background)",
                        cs.text_color.r, cs.text_color.g, cs.text_color.b
                    ),
                    Some("Remove hidden text or restore visible contrasting text color before release".to_string()),
                ));
            }
        }

        match &run.control {
            Some(InlineControl::Field(f)) => {
                // GOV-003: Unresolved ClickHere placeholder check
                if f.kind == FieldKind::ClickHere {
                    let txt = f.text.trim();
                    let instr = f.instruction.trim();
                    let looks_unresolved = txt.is_empty()
                        || (!instr.is_empty() && txt == instr)
                        || txt.contains("여기를 눌러")
                        || txt.contains("입력하세요");
                    if looks_unresolved {
                        findings.push(ValidationFinding::new(
                            "GOV-003",
                            Severity::Error,
                            &run_loc,
                            format!(
                                "Unresolved ClickHere placeholder field '{}' (text={:?})",
                                f.name, f.text
                            ),
                            Some("Replace template placeholder text with final content before printing".to_string()),
                        ));
                    }
                } else if let FieldKind::Unknown(ref raw_kind) = f.kind {
                    let lower = raw_kind.to_lowercase();
                    if lower.contains("comment")
                        || lower.contains("hidden")
                        || lower.contains("memo")
                        || lower.contains("script")
                        || lower.contains("track")
                    {
                        findings.push(ValidationFinding::new(
                            "GOV-004",
                            Severity::Error,
                            &run_loc,
                            format!("Print-unsafe hidden/review field '{raw_kind}' present"),
                            Some("Remove hidden comments, memos, or scripts prior to official release".to_string()),
                        ));
                    }
                }
            }
            Some(InlineControl::Table(tbl)) => {
                check_gov_table(doc, tbl, &format!("{loc}:tbl"), findings);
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
                    check_gov_para(
                        doc,
                        tp,
                        &format!("{run_loc}:textbox:p{tpi}"),
                        tb_bg,
                        findings,
                    );
                }
            }
            Some(InlineControl::Shape(sh)) => {
                let sh_bg = sh.fill_color.unwrap_or(para_bg);
                for (spi, sp) in sh.paragraphs.iter().enumerate() {
                    check_gov_para(doc, sp, &format!("{run_loc}:shape:p{spi}"), sh_bg, findings);
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (fpi, fp) in fn_obj.paragraphs.iter().enumerate() {
                    check_gov_para(
                        doc,
                        fp,
                        &format!("{run_loc}:footnote:p{fpi}"),
                        ColorRef::WHITE,
                        findings,
                    );
                }
            }
            _ => {}
        }
    }
}

fn check_gov_table(
    doc: &Document,
    tbl: &Table,
    tbl_loc: &str,
    findings: &mut Vec<ValidationFinding>,
) {
    let mut all_empty = true;
    let mut has_row0_header = false;

    for (ri, row) in tbl.rows.iter().enumerate() {
        for (ci, cell) in row.cells.iter().enumerate() {
            if !cell.plain_text().trim().is_empty() {
                all_empty = false;
            }
            if ri == 0 && cell.is_header {
                has_row0_header = true;
            }
            let cell_bg = if cell.border_fill_id != 0 {
                doc.doc_info
                    .border_fill(cell.border_fill_id)
                    .background_color
                    .unwrap_or(ColorRef::WHITE)
            } else {
                ColorRef::WHITE
            };
            for (cpi, cp) in cell.paragraphs.iter().enumerate() {
                check_gov_para(
                    doc,
                    cp,
                    &format!("{tbl_loc}:r{ri}c{ci}:p{cpi}"),
                    cell_bg,
                    findings,
                );
            }
        }
    }

    // GOV-006: Empty stub table
    if all_empty && !tbl.rows.is_empty() {
        findings.push(ValidationFinding::new(
            "GOV-006",
            Severity::Warning,
            tbl_loc,
            format!(
                "Empty stub table ({}x{}) contains no cell text",
                tbl.row_count, tbl.col_count
            ),
            Some("Populate the table or remove unused placeholder tables".to_string()),
        ));
    }

    // GOV-006: Multi-page table header repetition compliance
    if tbl.rows.len() >= 8 && (!tbl.repeat_header || !has_row0_header) {
        findings.push(ValidationFinding::new(
            "GOV-006",
            Severity::Warning,
            tbl_loc,
            format!(
                "Large table ({} rows) does not enable repeat_header with marked row-0 header cells",
                tbl.rows.len()
            ),
            Some("Mark row 0 cells with is_header=true and set Table.repeat_header=true".to_string()),
        ));
    }
}

/// Additional GOV checks over lossless HWP5/HWPX metadata (`FileHeader`, `DocInfoExt`, `ParagraphExt`).
pub fn run_gov_lossless_rules(lossless: &DocumentLossless, findings: &mut Vec<ValidationFinding>) {
    let fh = &lossless.file_header;

    // GOV-004: Unaccepted track changes & embedded scripts & hidden comments/memos
    if fh.has_track_changes() || !lossless.doc_info_ext.track_changes.is_empty() {
        findings.push(ValidationFinding::new(
            "GOV-004",
            Severity::Error,
            "docinfo:trackChanges",
            format!(
                "Document contains {} unaccepted track change record(s)",
                lossless.doc_info_ext.track_changes.len()
            ),
            Some("Accept or reject all tracked revisions before official publication".to_string()),
        ));
    }

    if fh.has_flag(FileHeader::FLAG_SCRIPT) {
        findings.push(ValidationFinding::new(
            "GOV-004",
            Severity::Error,
            "fileHeader",
            "Document FileHeader declares embedded script content (FLAG_SCRIPT)",
            Some("Strip embedded scripts prior to public-official distribution".to_string()),
        ));
    }

    for ((s_idx, p_idx), pext) in &lossless.paragraph_exts {
        let loc = format!("s{s_idx}:pi={p_idx}");
        if !pext.track_change_markers.is_empty() {
            findings.push(ValidationFinding::new(
                "GOV-004",
                Severity::Error,
                &loc,
                format!(
                    "Paragraph contains {} unresolved inline track-change marker(s)",
                    pext.track_change_markers.len()
                ),
                Some("Finalize all tracked changes in this paragraph".to_string()),
            ));
        }
        for ctrl in &pext.rich_controls {
            match ctrl {
                RichInlineControl::HiddenComment(_) => {
                    findings.push(ValidationFinding::new(
                        "GOV-004",
                        Severity::Error,
                        &loc,
                        "Paragraph contains a hidden comment control",
                        Some("Remove hidden comments before public distribution".to_string()),
                    ));
                }
                RichInlineControl::Memo(_) => {
                    findings.push(ValidationFinding::new(
                        "GOV-004",
                        Severity::Warning,
                        &loc,
                        "Paragraph contains an internal review memo",
                        Some("Delete review memos prior to final print/release".to_string()),
                    ));
                }
                _ => {}
            }
        }
    }

    // GOV-008: Externally linked RichBinDataItem
    for rbin in &lossless.doc_info_ext.rich_bin_data {
        if rbin.data_type == BinDataType::Link {
            findings.push(ValidationFinding::new(
                "GOV-008",
                Severity::Warning,
                format!("docinfo:richBinData={}", rbin.id),
                format!(
                    "BinData item id={} uses external Link storage (path={:?})",
                    rbin.id,
                    rbin.abs_path.as_deref().or(rbin.rel_path.as_deref())
                ),
                Some("Convert linked binary assets to embedded BinData".to_string()),
            ));
        }
    }

    // GOV-009: Distribution / encryption / DRM compliance checks
    if fh.is_encrypted() || fh.has_flag(FileHeader::FLAG_CERT_ENCRYPTED) {
        findings.push(ValidationFinding::new(
            "GOV-009",
            Severity::Warning,
            "fileHeader",
            "Document is password/certificate encrypted (may block archival indexing)",
            Some(
                "Verify whether unencrypted archival copy is required by retention policy"
                    .to_string(),
            ),
        ));
    }
    if fh.has_flag(FileHeader::FLAG_DRM) || fh.has_flag(FileHeader::FLAG_CERT_DRM) {
        findings.push(ValidationFinding::new(
            "GOV-009",
            Severity::Error,
            "fileHeader",
            "Document is protected by proprietary DRM flags (non-compliant for open public records)",
            Some("Remove DRM protection before public archival or citizen distribution".to_string()),
        ));
    }
    if fh.is_distribution() {
        findings.push(ValidationFinding::new(
            "GOV-009",
            Severity::Info,
            "fileHeader",
            "Document is flagged as read-only Distribution format (배포용 문서)",
            Some("Confirm distribution flag is intended for final public release".to_string()),
        ));
    }
}
