//! Structural Integrity Validation Suite (`STR-xxx`, `FONT-001`, `CHAR-001/002`,
//! `PARA-001/002`, `FIELD-001`, `BINDATA-001/002`, `TABLE-001..003`, `FORMAT-001`).

use crate::model::{Document, FieldKind, InlineControl, LineSpacingKind, Paragraph, Table};
use crate::units::HwpUnit;
use crate::validator::{Severity, ValidationFinding, ValidationProfile};
use std::collections::{HashMap, HashSet};

struct RefCatalog {
    font_ids: HashSet<u16>,
    char_shape_ids: HashSet<u16>,
    para_shape_ids: HashSet<u16>,
    style_ids: HashSet<u16>,
    border_fill_ids: HashSet<u16>,
    tab_def_ids: HashSet<u16>,
    bin_ids: HashSet<u16>,
    has_fonts: bool,
    has_char_shapes: bool,
    has_para_shapes: bool,
    has_styles: bool,
}

impl RefCatalog {
    fn from_doc(doc: &Document) -> Self {
        let di = &doc.doc_info;
        Self {
            font_ids: di.fonts.iter().map(|f| f.id).collect(),
            char_shape_ids: di.char_shapes.iter().map(|c| c.id).collect(),
            para_shape_ids: di.para_shapes.iter().map(|p| p.id).collect(),
            style_ids: di.styles.iter().map(|s| s.id).collect(),
            border_fill_ids: di.border_fills.iter().map(|b| b.id).collect(),
            tab_def_ids: di.tab_defs.iter().map(|t| t.id).collect(),
            bin_ids: di.bin_data.iter().map(|b| b.id).collect(),
            has_fonts: !di.fonts.is_empty(),
            has_char_shapes: !di.char_shapes.is_empty(),
            has_para_shapes: !di.para_shapes.is_empty(),
            has_styles: !di.styles.is_empty(),
        }
    }
}

pub fn run_structural_rules(
    doc: &Document,
    profile: &ValidationProfile,
    findings: &mut Vec<ValidationFinding>,
) {
    let refs = RefCatalog::from_doc(doc);

    // 1. Font face policy check (FONT-001)
    if let Some(allowed) = &profile.allowed_fonts {
        let allowed_set: HashSet<String> = allowed.iter().map(|s| s.to_lowercase()).collect();
        for f in &doc.doc_info.fonts {
            if !allowed_set.contains(&f.name.to_lowercase()) {
                findings.push(ValidationFinding::new(
                    "FONT-001",
                    Severity::Warning,
                    format!("docinfo:font={}", f.id),
                    format!("Font '{}' is not in allowed profile list", f.name),
                    Some("Replace with an approved standard font family".to_string()),
                ));
            }
        }
    }

    // 2. CharShape bounds & dangling font/border_fill refs
    for cs in &doc.doc_info.char_shapes {
        let pt = cs.base_size.to_pt();
        if cs.base_size.raw() <= 0 {
            findings.push(ValidationFinding::new(
                "STR-008",
                Severity::Error,
                format!("docinfo:charShape={}", cs.id),
                format!("CharShape has non-positive base_size ({pt:.2}pt)"),
                Some("Set base_size to a positive point size (e.g. 10.0pt)".to_string()),
            ));
        } else {
            if let Some(min_pt) = profile.min_font_pt
                && pt < min_pt
            {
                findings.push(ValidationFinding::new(
                    "CHAR-001",
                    Severity::Error,
                    format!("docinfo:charShape={}", cs.id),
                    format!("Font size {pt:.1}pt is smaller than minimum {min_pt:.1}pt"),
                    Some(format!("Increase font size to at least {min_pt:.1}pt")),
                ));
            }
            if let Some(max_pt) = profile.max_font_pt
                && pt > max_pt
            {
                findings.push(ValidationFinding::new(
                    "CHAR-002",
                    Severity::Warning,
                    format!("docinfo:charShape={}", cs.id),
                    format!("Font size {pt:.1}pt exceeds maximum {max_pt:.1}pt"),
                    Some(format!("Reduce font size to at most {max_pt:.1}pt")),
                ));
            }
        }

        if profile.check_dangling_refs {
            if refs.has_fonts {
                for (script_idx, &fid) in cs.font_ids.iter().enumerate() {
                    if !refs.font_ids.contains(&fid) {
                        findings.push(ValidationFinding::new(
                            "STR-006",
                            Severity::Error,
                            format!("docinfo:charShape={}:script={script_idx}", cs.id),
                            format!("CharShape references dangling font_id={fid}"),
                            Some(
                                "Point font_ids to a valid FontFace ID in DocInfo.fonts"
                                    .to_string(),
                            ),
                        ));
                    }
                }
            }
            if let Some(bf_id) = cs.border_fill_id
                && bf_id != 0
                && !refs.border_fill_ids.contains(&bf_id)
            {
                findings.push(ValidationFinding::new(
                    "STR-004",
                    Severity::Error,
                    format!("docinfo:charShape={}", cs.id),
                    format!("CharShape references dangling border_fill_id={bf_id}"),
                    Some(
                        "Register the BorderFill in DocInfo or reset border_fill_id to None"
                            .to_string(),
                    ),
                ));
            }
        }
    }

    // 3. ParaShape line spacing bounds & dangling border_fill/tab_def refs
    for ps in &doc.doc_info.para_shapes {
        if ps.line_spacing_kind == LineSpacingKind::Percent {
            if let Some(min_ls) = profile.min_line_spacing_pct
                && ps.line_spacing_value < min_ls
            {
                findings.push(ValidationFinding::new(
                    "PARA-001",
                    Severity::Warning,
                    format!("docinfo:paraShape={}", ps.id),
                    format!(
                        "Line spacing {}% is below minimum {}%",
                        ps.line_spacing_value, min_ls
                    ),
                    Some(format!("Increase line spacing to at least {min_ls}%")),
                ));
            }
            if let Some(max_ls) = profile.max_line_spacing_pct
                && ps.line_spacing_value > max_ls
            {
                findings.push(ValidationFinding::new(
                    "PARA-002",
                    Severity::Warning,
                    format!("docinfo:paraShape={}", ps.id),
                    format!(
                        "Line spacing {}% exceeds maximum {}%",
                        ps.line_spacing_value, max_ls
                    ),
                    Some(format!("Reduce line spacing to at most {max_ls}%")),
                ));
            }
        }

        if profile.check_dangling_refs {
            if ps.border_fill_id != 0 && !refs.border_fill_ids.contains(&ps.border_fill_id) {
                findings.push(ValidationFinding::new(
                    "STR-004",
                    Severity::Error,
                    format!("docinfo:paraShape={}", ps.id),
                    format!(
                        "ParaShape references dangling border_fill_id={}",
                        ps.border_fill_id
                    ),
                    Some("Register the BorderFill in DocInfo or set border_fill_id=0".to_string()),
                ));
            }
            if ps.tab_def_id != 0 && !refs.tab_def_ids.contains(&ps.tab_def_id) {
                findings.push(ValidationFinding::new(
                    "STR-007",
                    Severity::Error,
                    format!("docinfo:paraShape={}", ps.id),
                    format!("ParaShape references dangling tab_def_id={}", ps.tab_def_id),
                    Some("Register the TabDef in DocInfo or set tab_def_id=0".to_string()),
                ));
            }
        }
    }

    // 4. StyleDef dangling para_shape_id / char_shape_id
    if profile.check_dangling_refs {
        for st in &doc.doc_info.styles {
            if refs.has_para_shapes && !refs.para_shape_ids.contains(&st.para_shape_id) {
                findings.push(ValidationFinding::new(
                    "STR-007",
                    Severity::Error,
                    format!("docinfo:style={}", st.id),
                    format!(
                        "Style '{}' references dangling para_shape_id={}",
                        st.name, st.para_shape_id
                    ),
                    Some("Point style para_shape_id to an existing ParaShape".to_string()),
                ));
            }
            if refs.has_char_shapes && !refs.char_shape_ids.contains(&st.char_shape_id) {
                findings.push(ValidationFinding::new(
                    "STR-007",
                    Severity::Error,
                    format!("docinfo:style={}", st.id),
                    format!(
                        "Style '{}' references dangling char_shape_id={}",
                        st.name, st.char_shape_id
                    ),
                    Some("Point style char_shape_id to an existing CharShape".to_string()),
                ));
            }
        }
    }

    // 5. Section count & Page/Column geometry checks
    if doc.sections.is_empty() {
        findings.push(ValidationFinding::new(
            "STR-020",
            Severity::Error,
            "document",
            "Document contains zero sections",
            Some("Add at least one Section with a Paragraph".to_string()),
        ));
    }

    let mut seen_bookmarks: HashMap<String, String> = HashMap::new();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        let sec_loc = format!("s{s_idx}");

        if sec.paragraphs.is_empty() {
            findings.push(ValidationFinding::new(
                "STR-021",
                Severity::Warning,
                &sec_loc,
                format!("Section {s_idx} is empty (contains 0 paragraphs)"),
                Some("Remove the empty section or insert at least one paragraph".to_string()),
            ));
        }

        if profile.check_page_geometry {
            let pd = &sec.page_def;
            let eff_w = pd.effective_width().raw();
            let eff_h = pd.effective_height().raw();
            if eff_w <= 0 || eff_h <= 0 {
                findings.push(ValidationFinding::new(
                    "STR-022",
                    Severity::Error,
                    format!("{sec_loc}:pageDef"),
                    format!(
                        "Non-positive page dimensions ({:.1}mm x {:.1}mm)",
                        pd.effective_width().to_mm(),
                        pd.effective_height().to_mm()
                    ),
                    Some(
                        "Configure positive page width and height (e.g. A4 210mm x 297mm)"
                            .to_string(),
                    ),
                ));
            } else {
                let m = &pd.margins;
                if m.left.raw() < 0
                    || m.right.raw() < 0
                    || m.top.raw() < 0
                    || m.bottom.raw() < 0
                    || pd.header_margin.raw() < 0
                    || pd.footer_margin.raw() < 0
                    || pd.gutter.raw() < 0
                {
                    findings.push(ValidationFinding::new(
                        "STR-023",
                        Severity::Error,
                        format!("{sec_loc}:pageDef"),
                        "Page margins, header/footer margin, or gutter cannot be negative",
                        Some("Set all page margin values to non-negative dimensions".to_string()),
                    ));
                }

                let horiz_margins = m
                    .left
                    .raw()
                    .saturating_add(m.right.raw())
                    .saturating_add(pd.gutter.raw());
                if horiz_margins >= eff_w {
                    findings.push(ValidationFinding::new(
                        "STR-023",
                        Severity::Error,
                        format!("{sec_loc}:pageDef"),
                        format!(
                            "Horizontal margin sum ({:.1}mm) >= page width ({:.1}mm)",
                            HwpUnit::new(horiz_margins).to_mm(),
                            pd.effective_width().to_mm()
                        ),
                        Some("Reduce left/right/gutter margins so left + right + gutter < page_width".to_string()),
                    ));
                }

                let vert_margins = m
                    .top
                    .raw()
                    .saturating_add(m.bottom.raw())
                    .saturating_add(pd.header_margin.raw())
                    .saturating_add(pd.footer_margin.raw());
                if vert_margins >= eff_h {
                    findings.push(ValidationFinding::new(
                        "STR-023",
                        Severity::Error,
                        format!("{sec_loc}:pageDef"),
                        format!(
                            "Vertical margin sum ({:.1}mm) >= page height ({:.1}mm)",
                            HwpUnit::new(vert_margins).to_mm(),
                            pd.effective_height().to_mm()
                        ),
                        Some("Reduce top/bottom/header/footer margins to leave positive content height".to_string()),
                    ));
                }

                // Multi-column geometry check
                let cd = &sec.column_def;
                if cd.count == 0 {
                    findings.push(ValidationFinding::new(
                        "STR-024",
                        Severity::Error,
                        format!("{sec_loc}:columnDef"),
                        "Column count cannot be 0",
                        Some("Set column_def.count to at least 1".to_string()),
                    ));
                } else if cd.gap.raw() < 0 {
                    findings.push(ValidationFinding::new(
                        "STR-024",
                        Severity::Error,
                        format!("{sec_loc}:columnDef"),
                        format!("Column gap cannot be negative ({:.1}mm)", cd.gap.to_mm()),
                        Some("Set column_def.gap to a non-negative width".to_string()),
                    ));
                } else if cd.count > 1 && eff_w > horiz_margins {
                    let avail_w = eff_w - horiz_margins;
                    let total_gap = cd.gap.raw().saturating_mul(i32::from(cd.count) - 1);
                    if total_gap >= avail_w {
                        findings.push(ValidationFinding::new(
                            "STR-024",
                            Severity::Error,
                            format!("{sec_loc}:columnDef"),
                            format!(
                                "Column gaps ({:.1}mm across {} columns) leave zero or negative column width",
                                HwpUnit::new(total_gap).to_mm(),
                                cd.count
                            ),
                            Some("Reduce column count or inter-column gap".to_string()),
                        ));
                    }
                }
            }
        }

        // Traverse body paragraphs
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            validate_para(
                para,
                &format!("{sec_loc}:pi={p_idx}"),
                profile,
                &refs,
                &mut seen_bookmarks,
                findings,
            );
        }

        // Traverse headers & footers
        for (hi, hf) in sec.headers.iter().enumerate() {
            for (pi, p) in hf.paragraphs.iter().enumerate() {
                validate_para(
                    p,
                    &format!("{sec_loc}:header={hi}:pi={pi}"),
                    profile,
                    &refs,
                    &mut seen_bookmarks,
                    findings,
                );
            }
        }
        for (fi, hf) in sec.footers.iter().enumerate() {
            for (pi, p) in hf.paragraphs.iter().enumerate() {
                validate_para(
                    p,
                    &format!("{sec_loc}:footer={fi}:pi={pi}"),
                    profile,
                    &refs,
                    &mut seen_bookmarks,
                    findings,
                );
            }
        }
    }

    // 6. Unsupported elements info (FORMAT-001)
    for elem in &doc.unsupported_elements {
        findings.push(ValidationFinding::new(
            "FORMAT-001",
            Severity::Info,
            "document",
            format!("Contains unsupported import element: {elem}"),
            None,
        ));
    }
}

fn validate_para(
    para: &Paragraph,
    loc: &str,
    profile: &ValidationProfile,
    refs: &RefCatalog,
    seen_bookmarks: &mut HashMap<String, String>,
    findings: &mut Vec<ValidationFinding>,
) {
    if profile.check_dangling_refs {
        if refs.has_para_shapes && !refs.para_shape_ids.contains(&para.para_shape_id) {
            findings.push(ValidationFinding::new(
                "STR-002",
                Severity::Error,
                loc,
                format!(
                    "Paragraph references dangling para_shape_id={}",
                    para.para_shape_id
                ),
                Some("Use a valid ParaShape ID registered in DocInfo.para_shapes".to_string()),
            ));
        }
        if (refs.has_styles || para.style_id != 0) && !refs.style_ids.contains(&para.style_id) {
            findings.push(ValidationFinding::new(
                "STR-003",
                Severity::Error,
                loc,
                format!("Paragraph references dangling style_id={}", para.style_id),
                Some("Use a valid StyleDef ID registered in DocInfo.styles".to_string()),
            ));
        }
    }

    for (r_idx, run) in para.runs.iter().enumerate() {
        let run_loc = format!("{loc}:run={r_idx}");

        if profile.check_dangling_refs
            && refs.has_char_shapes
            && !refs.char_shape_ids.contains(&run.char_shape_id)
        {
            findings.push(ValidationFinding::new(
                "STR-001",
                Severity::Error,
                &run_loc,
                format!(
                    "Run references dangling char_shape_id={}",
                    run.char_shape_id
                ),
                Some("Use a valid CharShape ID registered in DocInfo.char_shapes".to_string()),
            ));
        }

        match &run.control {
            Some(InlineControl::Field(f)) => {
                if profile.disallow_unfilled_fields
                    && f.kind == FieldKind::ClickHere
                    && f.text.trim().is_empty()
                {
                    findings.push(ValidationFinding::new(
                        "FIELD-001",
                        Severity::Error,
                        &run_loc,
                        format!("Required field '{}' is empty", f.name),
                        Some("Fill in the ClickHere field value before publishing".to_string()),
                    ));
                }

                if profile.check_hyperlinks_and_equations {
                    match f.kind {
                        FieldKind::Hyperlink => {
                            let uri = if !f.command.trim().is_empty() {
                                f.command.trim()
                            } else {
                                f.instruction.trim()
                            };
                            if let Some(reason) = validate_hyperlink_uri(uri) {
                                findings.push(ValidationFinding::new(
                                    "STR-030",
                                    Severity::Error,
                                    &run_loc,
                                    format!("Invalid or unsafe hyperlink URI ({reason}): {uri:?}"),
                                    Some(
                                        "Use an http://, https://, mailto:, tel:, or #bookmark URI"
                                            .to_string(),
                                    ),
                                ));
                            }
                        }
                        FieldKind::Bookmark => {
                            let bm_name = f.name.trim();
                            if bm_name.is_empty() {
                                findings.push(ValidationFinding::new(
                                    "STR-032",
                                    Severity::Warning,
                                    &run_loc,
                                    "Bookmark has an empty ID/name",
                                    Some(
                                        "Assign a unique non-empty bookmark identifier".to_string(),
                                    ),
                                ));
                            } else if let Some(prev_loc) =
                                seen_bookmarks.insert(bm_name.to_string(), run_loc.clone())
                            {
                                findings.push(ValidationFinding::new(
                                    "STR-032",
                                    Severity::Error,
                                    &run_loc,
                                    format!(
                                        "Duplicate bookmark ID '{bm_name}' (first defined at {prev_loc})"
                                    ),
                                    Some("Rename the bookmark so every bookmark ID is unique".to_string()),
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some(InlineControl::Equation(eq)) if profile.check_hyperlinks_and_equations => {
                if let Some(err_msg) = validate_equation_syntax(&eq.script) {
                    findings.push(ValidationFinding::new(
                        "STR-031",
                        Severity::Error,
                        &run_loc,
                        format!("Malformed equation syntax ({err_msg}): {:?}", eq.script),
                        Some(
                            "Balance braces/brackets and verify Hancom equation operands"
                                .to_string(),
                        ),
                    ));
                }
            }
            Some(InlineControl::Picture(pic)) => {
                if profile.check_bin_data_refs && !refs.bin_ids.contains(&pic.bin_item_id) {
                    findings.push(ValidationFinding::new(
                        "BINDATA-001",
                        Severity::Error,
                        &run_loc,
                        format!(
                            "Picture references missing BinData item id={}",
                            pic.bin_item_id
                        ),
                        Some(
                            "Embed the image binary in DocInfo.bin_data or fix bin_item_id"
                                .to_string(),
                        ),
                    ));
                }
                if profile.check_page_geometry && (pic.width.raw() <= 0 || pic.height.raw() <= 0) {
                    findings.push(ValidationFinding::new(
                        "STR-025",
                        Severity::Warning,
                        &run_loc,
                        format!(
                            "Picture has non-positive dimensions ({:.1}mm x {:.1}mm)",
                            pic.width.to_mm(),
                            pic.height.to_mm()
                        ),
                        Some("Set positive width and height for the picture".to_string()),
                    ));
                }
            }
            Some(InlineControl::Emf(emf)) if profile.check_bin_data_refs => {
                if !refs.bin_ids.contains(&emf.bin_item_id) {
                    findings.push(ValidationFinding::new(
                        "BINDATA-002",
                        Severity::Error,
                        &run_loc,
                        format!("EMF references missing BinData item id={}", emf.bin_item_id),
                        Some(
                            "Embed the EMF payload in DocInfo.bin_data or fix bin_item_id"
                                .to_string(),
                        ),
                    ));
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                if profile.check_dangling_refs
                    && tb.border_fill_id != 0
                    && !refs.border_fill_ids.contains(&tb.border_fill_id)
                {
                    findings.push(ValidationFinding::new(
                        "STR-004",
                        Severity::Error,
                        &run_loc,
                        format!(
                            "TextBox references dangling border_fill_id={}",
                            tb.border_fill_id
                        ),
                        Some("Point border_fill_id to a valid BorderFill in DocInfo".to_string()),
                    ));
                }
                for (tpi, tp) in tb.paragraphs.iter().enumerate() {
                    validate_para(
                        tp,
                        &format!("{run_loc}:textbox:p{tpi}"),
                        profile,
                        refs,
                        seen_bookmarks,
                        findings,
                    );
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for (spi, sp) in sh.paragraphs.iter().enumerate() {
                    validate_para(
                        sp,
                        &format!("{run_loc}:shape:p{spi}"),
                        profile,
                        refs,
                        seen_bookmarks,
                        findings,
                    );
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (fpi, fp) in fn_obj.paragraphs.iter().enumerate() {
                    validate_para(
                        fp,
                        &format!("{run_loc}:footnote:p{fpi}"),
                        profile,
                        refs,
                        seen_bookmarks,
                        findings,
                    );
                }
            }
            Some(InlineControl::Table(tbl)) => {
                validate_table(
                    tbl,
                    &format!("{loc}:tbl"),
                    profile,
                    refs,
                    seen_bookmarks,
                    findings,
                );
            }
            _ => {}
        }
    }
}

fn validate_table(
    tbl: &Table,
    tbl_loc: &str,
    profile: &ValidationProfile,
    refs: &RefCatalog,
    seen_bookmarks: &mut HashMap<String, String>,
    findings: &mut Vec<ValidationFinding>,
) {
    if profile.check_dangling_refs
        && tbl.border_fill_id != 0
        && !refs.border_fill_ids.contains(&tbl.border_fill_id)
    {
        findings.push(ValidationFinding::new(
            "STR-004",
            Severity::Error,
            tbl_loc,
            format!(
                "Table references dangling border_fill_id={}",
                tbl.border_fill_id
            ),
            Some("Point table border_fill_id to a valid BorderFill in DocInfo".to_string()),
        ));
    }

    if profile.check_table_integrity {
        if tbl.row_count == 0 || tbl.col_count == 0 {
            findings.push(ValidationFinding::new(
                "STR-010",
                Severity::Error,
                tbl_loc,
                format!(
                    "Table has zero dimensions (row_count={}, col_count={})",
                    tbl.row_count, tbl.col_count
                ),
                Some("Ensure every table has at least 1 row and 1 column".to_string()),
            ));
        }

        if tbl.rows.len() != usize::from(tbl.row_count) {
            findings.push(ValidationFinding::new(
                "TABLE-001",
                Severity::Error,
                tbl_loc,
                format!(
                    "Declared row_count={} does not match actual rows={}",
                    tbl.row_count,
                    tbl.rows.len()
                ),
                Some("Synchronize Table.row_count with Table.rows.len()".to_string()),
            ));
        }

        if tbl.width.raw() <= 0 {
            findings.push(ValidationFinding::new(
                "STR-014",
                Severity::Error,
                tbl_loc,
                format!("Table has non-positive width ({:.1}mm)", tbl.width.to_mm()),
                Some("Set a positive table width within section content_width".to_string()),
            ));
        }
    }

    // Track cell occupancy coordinates for overlap detection
    let mut occupancy: HashMap<(u16, u16), (usize, usize)> = HashMap::new();

    for (ri, row) in tbl.rows.iter().enumerate() {
        for (ci, cell) in row.cells.iter().enumerate() {
            let cell_loc = format!("{tbl_loc}:r{ri}c{ci}");

            if profile.check_dangling_refs
                && cell.border_fill_id != 0
                && !refs.border_fill_ids.contains(&cell.border_fill_id)
            {
                findings.push(ValidationFinding::new(
                    "STR-004",
                    Severity::Error,
                    &cell_loc,
                    format!(
                        "Table cell references dangling border_fill_id={}",
                        cell.border_fill_id
                    ),
                    Some("Point cell border_fill_id to a valid BorderFill in DocInfo".to_string()),
                ));
            }

            if profile.check_table_integrity {
                if cell.col_span == 0 || cell.col.saturating_add(cell.col_span) > tbl.col_count {
                    findings.push(ValidationFinding::new(
                        "TABLE-002",
                        Severity::Error,
                        &cell_loc,
                        format!(
                            "Cell col ({}) + col_span ({}) exceeds table col_count ({})",
                            cell.col, cell.col_span, tbl.col_count
                        ),
                        Some("Clamp cell col_span to remain within table col_count".to_string()),
                    ));
                }
                if cell.row_span == 0 || cell.row.saturating_add(cell.row_span) > tbl.row_count {
                    findings.push(ValidationFinding::new(
                        "TABLE-003",
                        Severity::Error,
                        &cell_loc,
                        format!(
                            "Cell row ({}) + row_span ({}) exceeds table row_count ({})",
                            cell.row, cell.row_span, tbl.row_count
                        ),
                        Some("Clamp cell row_span to remain within table row_count".to_string()),
                    ));
                }
                if cell.width.raw() <= 0 {
                    findings.push(ValidationFinding::new(
                        "STR-014",
                        Severity::Warning,
                        &cell_loc,
                        format!("Cell has non-positive width ({:.1}mm)", cell.width.to_mm()),
                        Some("Assign a positive cell width".to_string()),
                    ));
                }

                // Occupancy overlap check (bounded to valid grid region)
                let r_end = cell.row.saturating_add(cell.row_span).min(tbl.row_count);
                let c_end = cell.col.saturating_add(cell.col_span).min(tbl.col_count);
                let mut overlap_reported = false;
                for gr in cell.row..r_end {
                    for gc in cell.col..c_end {
                        if let Some((prev_r, prev_c)) = occupancy.insert((gr, gc), (ri, ci))
                            && !overlap_reported
                        {
                            overlap_reported = true;
                            findings.push(ValidationFinding::new(
                                "STR-013",
                                Severity::Error,
                                &cell_loc,
                                format!(
                                    "Table cell occupancy overlap at grid ({gr}, {gc}) with cell r{prev_r}c{prev_c}"
                                ),
                                Some(
                                    "Adjust row/col coordinates and row_span/col_span so cells do not overlap"
                                        .to_string(),
                                ),
                            ));
                        }
                    }
                }
            }

            for (cpi, cp) in cell.paragraphs.iter().enumerate() {
                validate_para(
                    cp,
                    &format!("{cell_loc}:p{cpi}"),
                    profile,
                    refs,
                    seen_bookmarks,
                    findings,
                );
            }
        }
    }
}

/// Validates a hyperlink URI, rejecting empty URIs and dangerous injection schemes
/// (`javascript:`, `vbscript:`, `data:`, etc.). Returns `Some(reason)` if invalid.
pub(crate) fn validate_hyperlink_uri(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some("empty URI");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Some("contains control characters");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:") {
        return Some("disallowed javascript: scheme");
    }
    if lower.starts_with("vbscript:") {
        return Some("disallowed vbscript: scheme");
    }
    if lower.starts_with("data:") {
        return Some("disallowed data: URI scheme");
    }
    if !crate::paint::is_safe_uri_str(trimmed) {
        return Some("unsupported or unsafe URI scheme");
    }
    if (lower.starts_with("http://") || lower.starts_with("https://"))
        && trimmed
            .split("://")
            .nth(1)
            .is_none_or(|rest| rest.trim().is_empty())
    {
        return Some("missing hostname");
    }
    None
}

/// Validates Hancom/LaTeX equation script syntax for structural errors (empty script,
/// unbalanced braces/brackets/quotes, dangling binary/prefix keywords).
pub(crate) fn validate_equation_syntax(script: &str) -> Option<String> {
    let trimmed = script.trim();
    if trimmed.is_empty() {
        return Some("empty equation script".to_string());
    }

    let mut brace_depth = 0i32;
    let mut paren_depth = 0i32;
    let mut bracket_depth = 0i32;
    let mut in_quotes = false;
    let mut escaped = false;

    for ch in trimmed.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if in_quotes {
            continue;
        }
        match ch {
            '{' => brace_depth += 1,
            '}' => {
                brace_depth -= 1;
                if brace_depth < 0 {
                    return Some("unmatched closing '}'".to_string());
                }
            }
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return Some("unmatched closing ')'".to_string());
                }
            }
            '[' => bracket_depth += 1,
            ']' => {
                bracket_depth -= 1;
                if bracket_depth < 0 {
                    return Some("unmatched closing ']'".to_string());
                }
            }
            _ => {}
        }
    }

    if in_quotes {
        return Some("unclosed string literal '\"'".to_string());
    }
    if brace_depth != 0 {
        return Some(format!("unbalanced '{{}}' braces (depth={brace_depth})"));
    }
    if paren_depth != 0 {
        return Some(format!("unbalanced '()' parentheses (depth={paren_depth})"));
    }
    if bracket_depth != 0 {
        return Some(format!("unbalanced '[]' brackets (depth={bracket_depth})"));
    }

    // Check dangling Hancom equation keywords (`over` at start/end, `sqrt` at end)
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if let Some(&first) = words.first()
        && first.eq_ignore_ascii_case("over")
    {
        return Some("dangling binary operator 'over' at start of equation".to_string());
    }
    if let Some(&last) = words.last()
        && (last.eq_ignore_ascii_case("over") || last.eq_ignore_ascii_case("sqrt"))
    {
        return Some(format!("dangling keyword '{last}' without operand"));
    }

    None
}
