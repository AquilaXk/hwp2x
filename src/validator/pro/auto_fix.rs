//! Automated One-Click Document Auto-Fixer (`auto_fix`).
//!
//! Safely repairs structural, security, accessibility, and style-bloat issues in a
//! canonical [`Document`] IR so failing documents converge cleanly to passing
//! [`crate::validator::validate_document`] reports while recording every mutation
//! in an auditable [`AutoFixReport`].
//!
//! 100% pure-Rust and WASM-safe.

use crate::model::cascade::compact_doc_info;
use crate::model::{
    BorderFill, BorderLineKind, CharShape, Document, FieldKind, FontFace, HeadingKind,
    InlineControl, ParaShape, Paragraph, Section, StyleDef, TabAlign, TabDef, TabStop, Table,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// High-level category of an automated repair action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixCategory {
    DocumentStructure,
    DanglingReference,
    PageGeometry,
    TableIntegrity,
    UnsafeHyperlink,
    HiddenOrMicroText,
    HeadingHierarchy,
    StyleCompaction,
}

/// Exact record of a single automated fix applied to a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedFix {
    pub rule_id: String,
    pub category: FixCategory,
    pub location: String,
    pub description: String,
}

impl AppliedFix {
    pub fn new(
        rule_id: impl Into<String>,
        category: FixCategory,
        location: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            rule_id: rule_id.into(),
            category,
            location: location.into(),
            description: description.into(),
        }
    }
}

/// Configuration flags governing which auto-fix passes run in [`auto_fix_document`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoFixOptions {
    /// Ensure at least one section with at least one paragraph exists (`STR-020`).
    pub ensure_non_empty_sections: bool,
    /// Repair dangling `CharShape`, `ParaShape`, `BorderFill`, `TabDef`, `StyleDef`, and `FontFace` IDs.
    pub fix_dangling_refs: bool,
    /// Normalize non-positive `CharShape.base_size` (`<= 0`) to 10.0pt (`STR-008`).
    pub fix_non_positive_char_sizes: bool,
    /// Normalize invalid page dimensions, negative margins, `left + right >= width`,
    /// `top + bottom >= height`, and invalid multi-column gaps (`STR-022..024`).
    pub normalize_page_margins: bool,
    /// Repair table `row_count`/`col_count`, out-of-bounds spans, overlapping cells,
    /// non-positive widths, and missing header rows (`TABLE-001..003`, `STR-010/013/014`, `A11Y-003`).
    pub fix_table_spans_and_headers: bool,
    /// Strip dangerous or malformed hyperlink URIs (`javascript:`, `vbscript:`, `data:`, etc.) (`STR-030`).
    pub strip_dangerous_uris: bool,
    /// Disambiguate duplicate or empty bookmark IDs (`STR-032`).
    pub fix_duplicate_bookmarks: bool,
    /// Remove hidden foreground-equals-background (e.g. white-on-white) and micro-font text runs.
    pub remove_hidden_and_micro_text: bool,
    /// Point-size threshold below which text runs are removed as unreadable micro-font (default `1.0pt`).
    pub micro_font_remove_threshold_pt: f64,
    /// Normalize skipped outline heading levels (e.g. `H1 -> H3` becomes `H1 -> H2`) (`A11Y-002`).
    pub normalize_headings: bool,
    /// Deduplicate and garbage-collect unused styles via [`crate::model::cascade::compact_doc_info`].
    pub compact_styles: bool,
}

impl Default for AutoFixOptions {
    fn default() -> Self {
        Self {
            ensure_non_empty_sections: true,
            fix_dangling_refs: true,
            fix_non_positive_char_sizes: true,
            normalize_page_margins: true,
            fix_table_spans_and_headers: true,
            strip_dangerous_uris: true,
            fix_duplicate_bookmarks: true,
            remove_hidden_and_micro_text: true,
            micro_font_remove_threshold_pt: 1.0,
            normalize_headings: true,
            compact_styles: true,
        }
    }
}

/// Complete audit trail returned by [`auto_fix_document`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoFixReport {
    pub fixes: Vec<AppliedFix>,
    pub styles_compacted: usize,
}

impl AutoFixReport {
    pub fn total_fixes(&self) -> usize {
        self.fixes.len()
    }

    pub fn is_clean(&self) -> bool {
        self.fixes.is_empty()
    }

    pub fn has_rule(&self, rule_id: &str) -> bool {
        self.fixes.iter().any(|f| f.rule_id == rule_id)
    }

    pub fn count_by_category(&self, category: FixCategory) -> usize {
        self.fixes.iter().filter(|f| f.category == category).count()
    }
}

struct ValidIdSet {
    fonts: HashSet<u16>,
    char_shapes: HashSet<u16>,
    para_shapes: HashSet<u16>,
    border_fills: HashSet<u16>,
    tab_defs: HashSet<u16>,
    styles: HashSet<u16>,
    fallback_font: u16,
    fallback_cs: u16,
    fallback_ps: u16,
    fallback_style: u16,
}

impl ValidIdSet {
    fn from_doc(doc: &Document) -> Self {
        let di = &doc.doc_info;
        let fonts: HashSet<u16> = di.fonts.iter().map(|f| f.id).collect();
        let char_shapes: HashSet<u16> = di.char_shapes.iter().map(|c| c.id).collect();
        let para_shapes: HashSet<u16> = di.para_shapes.iter().map(|p| p.id).collect();
        let border_fills: HashSet<u16> = di.border_fills.iter().map(|b| b.id).collect();
        let tab_defs: HashSet<u16> = di.tab_defs.iter().map(|t| t.id).collect();
        let styles: HashSet<u16> = di.styles.iter().map(|s| s.id).collect();

        let fallback_font = if fonts.contains(&0) {
            0
        } else {
            di.fonts.first().map(|f| f.id).unwrap_or(0)
        };
        let fallback_cs = if char_shapes.contains(&0) {
            0
        } else {
            di.char_shapes.first().map(|c| c.id).unwrap_or(0)
        };
        let fallback_ps = if para_shapes.contains(&0) {
            0
        } else {
            di.para_shapes.first().map(|p| p.id).unwrap_or(0)
        };
        let fallback_style = if styles.contains(&0) {
            0
        } else {
            di.styles.first().map(|s| s.id).unwrap_or(0)
        };

        Self {
            fonts,
            char_shapes,
            para_shapes,
            border_fills,
            tab_defs,
            styles,
            fallback_font,
            fallback_cs,
            fallback_ps,
            fallback_style,
        }
    }
}

/// Automatically repairs structural, geometric, security, accessibility, and style-bloat
/// defects in `doc` according to `opts`, returning an [`AutoFixReport`] listing every applied fix.
pub fn auto_fix_document(doc: &mut Document, opts: &AutoFixOptions) -> AutoFixReport {
    let mut report = AutoFixReport::default();

    // 1. Ensure baseline document sections & DocInfo catalogs exist.
    if opts.ensure_non_empty_sections && doc.sections.is_empty() {
        let mut sec = Section::new(0);
        sec.paragraphs.push(Paragraph::default());
        doc.sections.push(sec);
        report.fixes.push(AppliedFix::new(
            "STR-020",
            FixCategory::DocumentStructure,
            "document",
            "Inserted default section 0 with an initial paragraph",
        ));
    }

    if opts.fix_dangling_refs {
        ensure_baseline_doc_info(doc, &mut report);
    }

    let valid_ids = ValidIdSet::from_doc(doc);

    // 2. Repair DocInfo internal dangling references & non-positive CharShape sizes.
    fix_doc_info_entries(doc, opts, &valid_ids, &mut report);

    // 3. Normalize invalid section page & multi-column geometry.
    if opts.normalize_page_margins {
        fix_section_geometry(doc, &mut report);
    }

    // 4. Snapshot CharShape / ParaShape / BorderFill lookup tables for hidden/micro text inspection.
    let style_lookup = StyleSnapshot::from_doc(doc);

    // 5. Recursively repair paragraphs, runs, hyperlinks, bookmarks, hidden/micro text, and tables.
    let mut seen_bookmarks: HashSet<String> = HashSet::new();
    let mut auto_bm_seq: usize = 1;
    for (s_idx, sec) in doc.sections.iter_mut().enumerate() {
        let sec_loc = format!("s{s_idx}");
        let content_w = sec.page_def.content_width();

        if opts.ensure_non_empty_sections && sec.paragraphs.is_empty() {
            sec.paragraphs.push(Paragraph::default());
            report.fixes.push(AppliedFix::new(
                "STR-021",
                FixCategory::DocumentStructure,
                &sec_loc,
                format!("Inserted default paragraph into empty section {s_idx}"),
            ));
        }

        for (p_idx, para) in sec.paragraphs.iter_mut().enumerate() {
            fix_paragraph_recursive(
                para,
                &format!("{sec_loc}:pi={p_idx}"),
                ColorRef::WHITE,
                content_w,
                opts,
                &valid_ids,
                &style_lookup,
                &mut seen_bookmarks,
                &mut auto_bm_seq,
                &mut report,
            );
        }
        for (hi, hf) in sec.headers.iter_mut().enumerate() {
            for (pi, p) in hf.paragraphs.iter_mut().enumerate() {
                fix_paragraph_recursive(
                    p,
                    &format!("{sec_loc}:header={hi}:pi={pi}"),
                    ColorRef::WHITE,
                    content_w,
                    opts,
                    &valid_ids,
                    &style_lookup,
                    &mut seen_bookmarks,
                    &mut auto_bm_seq,
                    &mut report,
                );
            }
        }
        for (fi, hf) in sec.footers.iter_mut().enumerate() {
            for (pi, p) in hf.paragraphs.iter_mut().enumerate() {
                fix_paragraph_recursive(
                    p,
                    &format!("{sec_loc}:footer={fi}:pi={pi}"),
                    ColorRef::WHITE,
                    content_w,
                    opts,
                    &valid_ids,
                    &style_lookup,
                    &mut seen_bookmarks,
                    &mut auto_bm_seq,
                    &mut report,
                );
            }
        }
    }

    // 6. Normalize skipped outline heading levels (e.g. H1 -> H3 => H1 -> H2).
    if opts.normalize_headings {
        fix_heading_hierarchy(doc, &mut report);
    }

    // 7. Compact unused & duplicate DocInfo styles via model::cascade::compact_doc_info.
    if opts.compact_styles {
        let compaction = compact_doc_info(doc);
        let removed = compaction.total_removed();
        report.styles_compacted = removed;
        if removed > 0 {
            report.fixes.push(AppliedFix::new(
                "OPT-COMPACT",
                FixCategory::StyleCompaction,
                "docinfo",
                format!(
                    "Compacted {} unused/duplicate style definitions (char_shapes: {}->{}, para_shapes: {}->{}, border_fills: {}->{})",
                    removed,
                    compaction.char_shapes_before,
                    compaction.char_shapes_after,
                    compaction.para_shapes_before,
                    compaction.para_shapes_after,
                    compaction.border_fills_before,
                    compaction.border_fills_after,
                ),
            ));
        }
    }

    // 8. Final safety check: if any surviving CharShape (e.g. slot 0 or referenced by a StyleDef)
    // still has sub-threshold micro-font size (< micro_font_remove_threshold_pt) after removing
    // micro-font runs, normalize its base_size to 10.0pt so structural CHAR-001 never fails on a
    // leftover unused StyleDef slot.
    if opts.remove_hidden_and_micro_text {
        let thresh = opts.micro_font_remove_threshold_pt.max(0.0);
        for cs in &mut doc.doc_info.char_shapes {
            let pt = cs.base_size.to_pt();
            if pt < thresh {
                cs.base_size = HwpUnit::from_pt(10.0);
                report.fixes.push(AppliedFix::new(
                    "CHAR-001",
                    FixCategory::HiddenOrMicroText,
                    format!("docinfo:charShape={}", cs.id),
                    format!(
                        "Normalized remaining micro-font CharShape base_size ({pt:.2}pt -> 10.0pt)"
                    ),
                ));
            }
        }
    }

    report
}

fn ensure_baseline_doc_info(doc: &mut Document, report: &mut AutoFixReport) {
    let di = &mut doc.doc_info;
    if di.fonts.is_empty() {
        di.fonts.push(FontFace::new(0, "함초롬바탕"));
        report.fixes.push(AppliedFix::new(
            "STR-006",
            FixCategory::DanglingReference,
            "docinfo:fonts",
            "Inserted fallback FontFace id=0 ('함초롬바탕') into empty font table",
        ));
    }
    if di.char_shapes.is_empty() {
        di.char_shapes.push(CharShape::default());
        report.fixes.push(AppliedFix::new(
            "STR-001",
            FixCategory::DanglingReference,
            "docinfo:charShapes",
            "Inserted default CharShape id=0 into empty char_shapes table",
        ));
    }
    if di.para_shapes.is_empty() {
        di.para_shapes.push(ParaShape::default());
        report.fixes.push(AppliedFix::new(
            "STR-002",
            FixCategory::DanglingReference,
            "docinfo:paraShapes",
            "Inserted default ParaShape id=0 into empty para_shapes table",
        ));
    }
    if di.border_fills.is_empty() {
        di.border_fills.push(BorderFill::default());
        report.fixes.push(AppliedFix::new(
            "STR-004",
            FixCategory::DanglingReference,
            "docinfo:borderFills",
            "Inserted default BorderFill id=0 into empty border_fills table",
        ));
    }
    if di.tab_defs.is_empty() {
        di.tab_defs.push(TabDef {
            id: 0,
            auto_tab_left: false,
            auto_tab_right: false,
            stops: vec![TabStop {
                position: HwpUnit::from_pt(40.0),
                align: TabAlign::Left,
                leader: BorderLineKind::None,
            }],
        });
        report.fixes.push(AppliedFix::new(
            "STR-007",
            FixCategory::DanglingReference,
            "docinfo:tabDefs",
            "Inserted default TabDef id=0 into empty tab_defs table",
        ));
    }
    if di.styles.is_empty() {
        let ps_id = di.para_shapes.first().map(|p| p.id).unwrap_or(0);
        let cs_id = di.char_shapes.first().map(|c| c.id).unwrap_or(0);
        di.styles.push(StyleDef {
            id: 0,
            name: "바탕글".to_string(),
            english_name: "Normal".to_string(),
            para_shape_id: ps_id,
            char_shape_id: cs_id,
        });
        report.fixes.push(AppliedFix::new(
            "STR-003",
            FixCategory::DanglingReference,
            "docinfo:styles",
            "Inserted default StyleDef id=0 ('바탕글') into empty styles table",
        ));
    }
}

fn fix_doc_info_entries(
    doc: &mut Document,
    opts: &AutoFixOptions,
    valid: &ValidIdSet,
    report: &mut AutoFixReport,
) {
    for cs in &mut doc.doc_info.char_shapes {
        if opts.fix_non_positive_char_sizes && cs.base_size.raw() <= 0 {
            let old_pt = cs.base_size.to_pt();
            cs.base_size = HwpUnit::from_pt(10.0);
            report.fixes.push(AppliedFix::new(
                "STR-008",
                FixCategory::DanglingReference,
                format!("docinfo:charShape={}", cs.id),
                format!("Repaired non-positive CharShape base_size ({old_pt:.2}pt -> 10.0pt)"),
            ));
        }

        if opts.fix_dangling_refs {
            for (script_idx, fid) in cs.font_ids.iter_mut().enumerate() {
                if !valid.fonts.contains(fid) {
                    let old_fid = *fid;
                    *fid = valid.fallback_font;
                    report.fixes.push(AppliedFix::new(
                        "STR-006",
                        FixCategory::DanglingReference,
                        format!("docinfo:charShape={}:script={script_idx}", cs.id),
                        format!(
                            "Remapped dangling font_id={old_fid} -> {}",
                            valid.fallback_font
                        ),
                    ));
                }
            }
            if let Some(bf_id) = cs.border_fill_id
                && bf_id != 0
                && !valid.border_fills.contains(&bf_id)
            {
                cs.border_fill_id = None;
                report.fixes.push(AppliedFix::new(
                    "STR-004",
                    FixCategory::DanglingReference,
                    format!("docinfo:charShape={}", cs.id),
                    format!("Cleared dangling CharShape border_fill_id={bf_id}"),
                ));
            }
        }
    }

    if opts.fix_dangling_refs {
        for ps in &mut doc.doc_info.para_shapes {
            if ps.border_fill_id != 0 && !valid.border_fills.contains(&ps.border_fill_id) {
                let old_bf = ps.border_fill_id;
                ps.border_fill_id = 0;
                report.fixes.push(AppliedFix::new(
                    "STR-004",
                    FixCategory::DanglingReference,
                    format!("docinfo:paraShape={}", ps.id),
                    format!("Reset dangling ParaShape border_fill_id={old_bf} -> 0"),
                ));
            }
            if ps.tab_def_id != 0 && !valid.tab_defs.contains(&ps.tab_def_id) {
                let old_td = ps.tab_def_id;
                ps.tab_def_id = 0;
                report.fixes.push(AppliedFix::new(
                    "STR-007",
                    FixCategory::DanglingReference,
                    format!("docinfo:paraShape={}", ps.id),
                    format!("Reset dangling ParaShape tab_def_id={old_td} -> 0"),
                ));
            }
        }

        for st in &mut doc.doc_info.styles {
            if !valid.para_shapes.contains(&st.para_shape_id) {
                let old_ps = st.para_shape_id;
                st.para_shape_id = valid.fallback_ps;
                report.fixes.push(AppliedFix::new(
                    "STR-007",
                    FixCategory::DanglingReference,
                    format!("docinfo:style={}", st.id),
                    format!(
                        "Remapped dangling Style '{}' para_shape_id={old_ps} -> {}",
                        st.name, valid.fallback_ps
                    ),
                ));
            }
            if !valid.char_shapes.contains(&st.char_shape_id) {
                let old_cs = st.char_shape_id;
                st.char_shape_id = valid.fallback_cs;
                report.fixes.push(AppliedFix::new(
                    "STR-007",
                    FixCategory::DanglingReference,
                    format!("docinfo:style={}", st.id),
                    format!(
                        "Remapped dangling Style '{}' char_shape_id={old_cs} -> {}",
                        st.name, valid.fallback_cs
                    ),
                ));
            }
        }
    }
}

fn fix_section_geometry(doc: &mut Document, report: &mut AutoFixReport) {
    for (s_idx, sec) in doc.sections.iter_mut().enumerate() {
        let sec_loc = format!("s{s_idx}");
        let pd = &mut sec.page_def;

        if pd.effective_width().raw() <= 0 || pd.effective_height().raw() <= 0 {
            pd.width = HwpUnit::A4_WIDTH;
            pd.height = HwpUnit::A4_HEIGHT;
            report.fixes.push(AppliedFix::new(
                "STR-022",
                FixCategory::PageGeometry,
                format!("{sec_loc}:pageDef"),
                "Normalized non-positive page dimensions to standard A4 (210mm x 297mm)",
            ));
        }

        // Clamp negative margins/gutter/header/footer to zero.
        let mut clamped_neg = false;
        if pd.margins.left.raw() < 0 {
            pd.margins.left = HwpUnit::ZERO;
            clamped_neg = true;
        }
        if pd.margins.right.raw() < 0 {
            pd.margins.right = HwpUnit::ZERO;
            clamped_neg = true;
        }
        if pd.margins.top.raw() < 0 {
            pd.margins.top = HwpUnit::ZERO;
            clamped_neg = true;
        }
        if pd.margins.bottom.raw() < 0 {
            pd.margins.bottom = HwpUnit::ZERO;
            clamped_neg = true;
        }
        if pd.header_margin.raw() < 0 {
            pd.header_margin = HwpUnit::ZERO;
            clamped_neg = true;
        }
        if pd.footer_margin.raw() < 0 {
            pd.footer_margin = HwpUnit::ZERO;
            clamped_neg = true;
        }
        if pd.gutter.raw() < 0 {
            pd.gutter = HwpUnit::ZERO;
            clamped_neg = true;
        }
        if clamped_neg {
            report.fixes.push(AppliedFix::new(
                "STR-023",
                FixCategory::PageGeometry,
                format!("{sec_loc}:pageDef"),
                "Clamped negative page margin / header / footer / gutter values to 0mm",
            ));
        }

        let eff_w = pd.effective_width().raw();
        let eff_h = pd.effective_height().raw();

        // Normalize horizontal margins when left + right + gutter >= effective width.
        let horiz = pd
            .margins
            .left
            .raw()
            .saturating_add(pd.margins.right.raw())
            .saturating_add(pd.gutter.raw());
        if horiz >= eff_w {
            let safe_side = HwpUnit::from_mm(20.0).raw().min(eff_w / 5).max(0);
            pd.margins.left = HwpUnit::new(safe_side);
            pd.margins.right = HwpUnit::new(safe_side);
            pd.gutter = HwpUnit::ZERO;
            report.fixes.push(AppliedFix::new(
                "STR-023",
                FixCategory::PageGeometry,
                format!("{sec_loc}:pageDef"),
                format!(
                    "Normalized overflowing horizontal margins ({:.1}mm >= {:.1}mm) to {:.1}mm left/right",
                    HwpUnit::new(horiz).to_mm(),
                    HwpUnit::new(eff_w).to_mm(),
                    HwpUnit::new(safe_side).to_mm(),
                ),
            ));
        }

        // Normalize vertical margins when top + bottom + header + footer >= effective height.
        let vert = pd
            .margins
            .top
            .raw()
            .saturating_add(pd.margins.bottom.raw())
            .saturating_add(pd.header_margin.raw())
            .saturating_add(pd.footer_margin.raw());
        if vert >= eff_h {
            let safe_top = HwpUnit::from_mm(20.0).raw().min(eff_h / 8).max(0);
            let safe_bot = HwpUnit::from_mm(15.0).raw().min(eff_h / 8).max(0);
            let safe_hf = HwpUnit::from_mm(10.0).raw().min(eff_h / 12).max(0);
            pd.margins.top = HwpUnit::new(safe_top);
            pd.margins.bottom = HwpUnit::new(safe_bot);
            pd.header_margin = HwpUnit::new(safe_hf);
            pd.footer_margin = HwpUnit::new(safe_hf);
            report.fixes.push(AppliedFix::new(
                "STR-023",
                FixCategory::PageGeometry,
                format!("{sec_loc}:pageDef"),
                format!(
                    "Normalized overflowing vertical margins ({:.1}mm >= {:.1}mm) to printable bounds",
                    HwpUnit::new(vert).to_mm(),
                    HwpUnit::new(eff_h).to_mm(),
                ),
            ));
        }

        // Multi-column geometry normalization.
        let cd = &mut sec.column_def;
        if cd.count == 0 {
            cd.count = 1;
            report.fixes.push(AppliedFix::new(
                "STR-024",
                FixCategory::PageGeometry,
                format!("{sec_loc}:columnDef"),
                "Reset invalid column count 0 -> 1",
            ));
        }
        if cd.gap.raw() < 0 {
            cd.gap = HwpUnit::ZERO;
            report.fixes.push(AppliedFix::new(
                "STR-024",
                FixCategory::PageGeometry,
                format!("{sec_loc}:columnDef"),
                "Clamped negative column gap to 0mm",
            ));
        }
        if cd.count > 1 {
            let horiz_now = pd
                .margins
                .left
                .raw()
                .saturating_add(pd.margins.right.raw())
                .saturating_add(pd.gutter.raw());
            let avail_w = (eff_w - horiz_now).max(0);
            let gaps = i32::from(cd.count) - 1;
            let total_gap = cd.gap.raw().saturating_mul(gaps);
            if total_gap >= avail_w {
                let safe_gap = (avail_w / (gaps * 4).max(1)).max(0);
                cd.gap = HwpUnit::new(safe_gap);
                report.fixes.push(AppliedFix::new(
                    "STR-024",
                    FixCategory::PageGeometry,
                    format!("{sec_loc}:columnDef"),
                    format!(
                        "Reduced overflowing column gap to {:.1}mm across {} columns",
                        cd.gap.to_mm(),
                        cd.count
                    ),
                ));
            }
        }
    }
}

struct StyleSnapshot {
    char_shapes: HashMap<u16, (ColorRef, Option<ColorRef>, f64)>,
    para_bg: HashMap<u16, Option<ColorRef>>,
    bf_bg: HashMap<u16, Option<ColorRef>>,
}

impl StyleSnapshot {
    fn from_doc(doc: &Document) -> Self {
        let mut bf_bg = HashMap::new();
        for bf in &doc.doc_info.border_fills {
            bf_bg.insert(bf.id, bf.background_color);
        }
        let mut char_shapes = HashMap::new();
        for cs in &doc.doc_info.char_shapes {
            char_shapes.insert(cs.id, (cs.text_color, cs.shade_color, cs.base_size.to_pt()));
        }
        let mut para_bg = HashMap::new();
        for ps in &doc.doc_info.para_shapes {
            let bg = if ps.border_fill_id != 0 {
                bf_bg.get(&ps.border_fill_id).copied().flatten()
            } else {
                None
            };
            para_bg.insert(ps.id, bg);
        }
        Self {
            char_shapes,
            para_bg,
            bf_bg,
        }
    }

    fn char_props(&self, cs_id: u16) -> (ColorRef, Option<ColorRef>, f64) {
        self.char_shapes
            .get(&cs_id)
            .copied()
            .unwrap_or((ColorRef::BLACK, None, 10.0))
    }

    fn effective_para_bg(&self, ps_id: u16, inherited: ColorRef) -> ColorRef {
        self.para_bg
            .get(&ps_id)
            .copied()
            .flatten()
            .unwrap_or(inherited)
    }

    fn effective_bf_bg(&self, bf_id: u16, inherited: ColorRef) -> ColorRef {
        if bf_id == 0 {
            inherited
        } else {
            self.bf_bg
                .get(&bf_id)
                .copied()
                .flatten()
                .unwrap_or(inherited)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fix_paragraph_recursive(
    para: &mut Paragraph,
    loc: &str,
    inherited_bg: ColorRef,
    content_w: HwpUnit,
    opts: &AutoFixOptions,
    valid: &ValidIdSet,
    snapshot: &StyleSnapshot,
    seen_bookmarks: &mut HashSet<String>,
    auto_bm_seq: &mut usize,
    report: &mut AutoFixReport,
) {
    if opts.fix_dangling_refs {
        if !valid.para_shapes.contains(&para.para_shape_id) {
            let old = para.para_shape_id;
            para.para_shape_id = valid.fallback_ps;
            report.fixes.push(AppliedFix::new(
                "STR-002",
                FixCategory::DanglingReference,
                loc,
                format!(
                    "Remapped dangling paragraph para_shape_id={old} -> {}",
                    valid.fallback_ps
                ),
            ));
        }
        if !valid.styles.contains(&para.style_id) {
            let old = para.style_id;
            para.style_id = valid.fallback_style;
            report.fixes.push(AppliedFix::new(
                "STR-003",
                FixCategory::DanglingReference,
                loc,
                format!(
                    "Remapped dangling paragraph style_id={old} -> {}",
                    valid.fallback_style
                ),
            ));
        }
    }

    let para_bg = snapshot.effective_para_bg(para.para_shape_id, inherited_bg);

    let mut drop_indices: Vec<usize> = Vec::new();

    for (r_idx, run) in para.runs.iter_mut().enumerate() {
        let run_loc = format!("{loc}:run={r_idx}");

        if opts.fix_dangling_refs && !valid.char_shapes.contains(&run.char_shape_id) {
            let old = run.char_shape_id;
            run.char_shape_id = valid.fallback_cs;
            report.fixes.push(AppliedFix::new(
                "STR-001",
                FixCategory::DanglingReference,
                &run_loc,
                format!(
                    "Remapped dangling run char_shape_id={old} -> {}",
                    valid.fallback_cs
                ),
            ));
        }

        // Hidden white-on-white / same-fg-as-bg and micro-font (< threshold) removal.
        if opts.remove_hidden_and_micro_text && !run.text.trim().is_empty() {
            let (fg, shade, size_pt) = snapshot.char_props(run.char_shape_id);
            let bg = shade.unwrap_or(para_bg);
            let is_hidden = fg == bg;
            let is_micro = size_pt < opts.micro_font_remove_threshold_pt;

            if is_hidden || is_micro {
                let (rule_id, desc) = if is_hidden {
                    (
                        "GOV-004",
                        format!(
                            "Removed hidden text run (fg=#{:02X}{:02X}{:02X} matched bg=#{:02X}{:02X}{:02X})",
                            fg.r, fg.g, fg.b, bg.r, bg.g, bg.b
                        ),
                    )
                } else {
                    (
                        "A11Y-005",
                        format!(
                            "Removed unreadable micro-font text run ({size_pt:.2}pt < {:.2}pt)",
                            opts.micro_font_remove_threshold_pt
                        ),
                    )
                };
                report.fixes.push(AppliedFix::new(
                    rule_id,
                    FixCategory::HiddenOrMicroText,
                    &run_loc,
                    desc,
                ));
                if run.control.is_none() {
                    drop_indices.push(r_idx);
                    continue;
                } else {
                    run.text.clear();
                }
            }
        }

        // Inspect / mutate inline control.
        let mut strip_hyperlink_text: Option<String> = None;

        match &mut run.control {
            Some(InlineControl::Field(f)) => match f.kind {
                FieldKind::Hyperlink if opts.strip_dangerous_uris => {
                    let uri = if !f.command.trim().is_empty() {
                        f.command.trim()
                    } else {
                        f.instruction.trim()
                    };
                    if let Some(reason) = crate::validator::structural::validate_hyperlink_uri(uri)
                    {
                        report.fixes.push(AppliedFix::new(
                            "STR-030",
                            FixCategory::UnsafeHyperlink,
                            &run_loc,
                            format!("Stripped dangerous/invalid hyperlink URI ({reason}): {uri:?}"),
                        ));
                        strip_hyperlink_text = Some(f.text.clone());
                    }
                }
                FieldKind::Bookmark if opts.fix_duplicate_bookmarks => {
                    let trimmed = f.name.trim().to_string();
                    if trimmed.is_empty() {
                        let mut candidate = format!("bm_auto_{}", *auto_bm_seq);
                        *auto_bm_seq += 1;
                        while seen_bookmarks.contains(&candidate) {
                            candidate = format!("bm_auto_{}", *auto_bm_seq);
                            *auto_bm_seq += 1;
                        }
                        f.name = candidate.clone();
                        seen_bookmarks.insert(candidate.clone());
                        report.fixes.push(AppliedFix::new(
                            "STR-032",
                            FixCategory::DocumentStructure,
                            &run_loc,
                            format!(
                                "Assigned non-empty identifier '{candidate}' to empty bookmark"
                            ),
                        ));
                    } else if !seen_bookmarks.insert(trimmed.clone()) {
                        let mut suffix = 2usize;
                        let mut candidate = format!("{trimmed}_{suffix}");
                        while seen_bookmarks.contains(&candidate) {
                            suffix += 1;
                            candidate = format!("{trimmed}_{suffix}");
                        }
                        f.name = candidate.clone();
                        seen_bookmarks.insert(candidate.clone());
                        report.fixes.push(AppliedFix::new(
                            "STR-032",
                            FixCategory::DocumentStructure,
                            &run_loc,
                            format!(
                                "Renamed duplicate bookmark '{trimmed}' -> '{candidate}' for uniqueness"
                            ),
                        ));
                    }
                }
                _ => {}
            },
            Some(InlineControl::TextBox(tb)) => {
                if opts.fix_dangling_refs
                    && tb.border_fill_id != 0
                    && !valid.border_fills.contains(&tb.border_fill_id)
                {
                    let old = tb.border_fill_id;
                    tb.border_fill_id = 0;
                    report.fixes.push(AppliedFix::new(
                        "STR-004",
                        FixCategory::DanglingReference,
                        &run_loc,
                        format!("Reset dangling TextBox border_fill_id={old} -> 0"),
                    ));
                }
                let tb_bg = snapshot.effective_bf_bg(tb.border_fill_id, para_bg);
                for (tpi, tp) in tb.paragraphs.iter_mut().enumerate() {
                    fix_paragraph_recursive(
                        tp,
                        &format!("{run_loc}:textbox:p{tpi}"),
                        tb_bg,
                        content_w,
                        opts,
                        valid,
                        snapshot,
                        seen_bookmarks,
                        auto_bm_seq,
                        report,
                    );
                }
            }
            Some(InlineControl::Shape(sh)) => {
                let sh_bg = sh.fill_color.unwrap_or(para_bg);
                for (spi, sp) in sh.paragraphs.iter_mut().enumerate() {
                    fix_paragraph_recursive(
                        sp,
                        &format!("{run_loc}:shape:p{spi}"),
                        sh_bg,
                        content_w,
                        opts,
                        valid,
                        snapshot,
                        seen_bookmarks,
                        auto_bm_seq,
                        report,
                    );
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (fpi, fp) in fn_obj.paragraphs.iter_mut().enumerate() {
                    fix_paragraph_recursive(
                        fp,
                        &format!("{run_loc}:footnote:p{fpi}"),
                        ColorRef::WHITE,
                        content_w,
                        opts,
                        valid,
                        snapshot,
                        seen_bookmarks,
                        auto_bm_seq,
                        report,
                    );
                }
            }
            Some(InlineControl::Table(tbl)) => {
                fix_table_recursive(
                    tbl,
                    &format!("{loc}:tbl"),
                    content_w,
                    opts,
                    valid,
                    snapshot,
                    seen_bookmarks,
                    auto_bm_seq,
                    report,
                );
            }
            _ => {}
        }

        if let Some(preserved_text) = strip_hyperlink_text {
            run.control = None;
            if run.text.is_empty() && !preserved_text.is_empty() {
                run.text = preserved_text;
            }
            if run.text.is_empty() {
                drop_indices.push(r_idx);
            }
        }
    }

    for idx in drop_indices.into_iter().rev() {
        para.runs.remove(idx);
    }
}

#[allow(clippy::too_many_arguments)]
fn fix_table_recursive(
    tbl: &mut Table,
    tbl_loc: &str,
    content_w: HwpUnit,
    opts: &AutoFixOptions,
    valid: &ValidIdSet,
    snapshot: &StyleSnapshot,
    seen_bookmarks: &mut HashSet<String>,
    auto_bm_seq: &mut usize,
    report: &mut AutoFixReport,
) {
    if opts.fix_dangling_refs
        && tbl.border_fill_id != 0
        && !valid.border_fills.contains(&tbl.border_fill_id)
    {
        let old = tbl.border_fill_id;
        tbl.border_fill_id = 0;
        report.fixes.push(AppliedFix::new(
            "STR-004",
            FixCategory::DanglingReference,
            tbl_loc,
            format!("Reset dangling Table border_fill_id={old} -> 0"),
        ));
    }

    if opts.fix_table_spans_and_headers {
        // Ensure positive table width.
        if tbl.width.raw() <= 0 {
            let safe_w = content_w.max(HwpUnit::from_mm(40.0));
            tbl.width = safe_w;
            report.fixes.push(AppliedFix::new(
                "STR-014",
                FixCategory::TableIntegrity,
                tbl_loc,
                format!(
                    "Repaired non-positive table width to {:.1}mm",
                    safe_w.to_mm()
                ),
            ));
        }

        // Ensure at least 1 row & 1 column.
        if tbl.rows.is_empty() {
            let cols = tbl.col_count.max(1);
            let fallback = Table::new_grid(tbl.id, 1, cols, tbl.width);
            tbl.rows = fallback.rows;
            tbl.row_count = 1;
            tbl.col_count = cols;
            report.fixes.push(AppliedFix::new(
                "STR-010",
                FixCategory::TableIntegrity,
                tbl_loc,
                format!("Inserted default 1x{cols} row into zero-row table"),
            ));
        }

        if tbl.rows.len() != usize::from(tbl.row_count) {
            let old = tbl.row_count;
            tbl.row_count = tbl.rows.len().min(usize::from(u16::MAX)) as u16;
            report.fixes.push(AppliedFix::new(
                "TABLE-001",
                FixCategory::TableIntegrity,
                tbl_loc,
                format!(
                    "Synchronized Table.row_count ({old} -> {}) to match actual rows",
                    tbl.row_count
                ),
            ));
        }

        if tbl.col_count == 0 {
            let inferred = tbl
                .rows
                .iter()
                .map(|r| r.cells.len())
                .max()
                .unwrap_or(1)
                .max(1)
                .min(usize::from(u16::MAX)) as u16;
            tbl.col_count = inferred;
            report.fixes.push(AppliedFix::new(
                "STR-010",
                FixCategory::TableIntegrity,
                tbl_loc,
                format!("Repaired Table.col_count (0 -> {inferred})"),
            ));
        }

        let row_count = tbl.row_count;
        let col_count = tbl.col_count;
        let default_col_w = HwpUnit::new((tbl.width.raw() / i32::from(col_count)).max(1));

        // Collect all cell anchor positions so spanning cells never collide with another cell's anchor.
        let mut anchors: HashSet<(u16, u16)> = HashSet::new();
        for (ri, row) in tbl.rows.iter_mut().enumerate() {
            for (ci, cell) in row.cells.iter_mut().enumerate() {
                if cell.row >= row_count {
                    let old_r = cell.row;
                    cell.row = (ri as u16).min(row_count.saturating_sub(1));
                    report.fixes.push(AppliedFix::new(
                        "TABLE-003",
                        FixCategory::TableIntegrity,
                        format!("{tbl_loc}:r{ri}c{ci}"),
                        format!("Clamped out-of-bounds cell.row ({old_r} -> {})", cell.row),
                    ));
                }
                if cell.col >= col_count {
                    let old_c = cell.col;
                    cell.col = (ci as u16).min(col_count.saturating_sub(1));
                    report.fixes.push(AppliedFix::new(
                        "TABLE-002",
                        FixCategory::TableIntegrity,
                        format!("{tbl_loc}:r{ri}c{ci}"),
                        format!("Clamped out-of-bounds cell.col ({old_c} -> {})", cell.col),
                    ));
                }
                anchors.insert((cell.row, cell.col));
            }
        }

        // Clamp spans to table bounds and eliminate occupancy overlaps.
        let mut occupied: HashSet<(u16, u16)> = HashSet::new();
        for (ri, row) in tbl.rows.iter_mut().enumerate() {
            let mut remove_cells: Vec<usize> = Vec::new();
            for (ci, cell) in row.cells.iter_mut().enumerate() {
                let cell_loc = format!("{tbl_loc}:r{ri}c{ci}");

                if cell.width.raw() <= 0 {
                    cell.width = default_col_w;
                    report.fixes.push(AppliedFix::new(
                        "STR-014",
                        FixCategory::TableIntegrity,
                        &cell_loc,
                        format!(
                            "Assigned positive cell width ({:.1}mm)",
                            default_col_w.to_mm()
                        ),
                    ));
                }

                // Clamp col_span within [1, col_count - cell.col].
                let max_col_span = col_count.saturating_sub(cell.col).max(1);
                if cell.col_span == 0 || cell.col_span > max_col_span {
                    let old = cell.col_span;
                    cell.col_span = cell.col_span.clamp(1, max_col_span);
                    report.fixes.push(AppliedFix::new(
                        "TABLE-002",
                        FixCategory::TableIntegrity,
                        &cell_loc,
                        format!(
                            "Clamped out-of-bounds cell col_span ({old} -> {}) within col_count={col_count}",
                            cell.col_span
                        ),
                    ));
                }

                // Clamp row_span within [1, row_count - cell.row].
                let max_row_span = row_count.saturating_sub(cell.row).max(1);
                if cell.row_span == 0 || cell.row_span > max_row_span {
                    let old = cell.row_span;
                    cell.row_span = cell.row_span.clamp(1, max_row_span);
                    report.fixes.push(AppliedFix::new(
                        "TABLE-003",
                        FixCategory::TableIntegrity,
                        &cell_loc,
                        format!(
                            "Clamped out-of-bounds cell row_span ({old} -> {}) within row_count={row_count}",
                            cell.row_span
                        ),
                    ));
                }

                // If this cell's anchor is already occupied (duplicate coordinate), drop duplicate cell.
                if occupied.contains(&(cell.row, cell.col)) {
                    remove_cells.push(ci);
                    report.fixes.push(AppliedFix::new(
                        "STR-013",
                        FixCategory::TableIntegrity,
                        &cell_loc,
                        format!(
                            "Removed overlapping duplicate cell at occupied grid ({}, {})",
                            cell.row, cell.col
                        ),
                    ));
                    continue;
                }

                // Trim col_span so it doesn't collide with occupied cells or another cell's anchor.
                let orig_cs = cell.col_span;
                let orig_rs = cell.row_span;
                let mut safe_cs = 1u16;
                while safe_cs < cell.col_span {
                    let next_c = cell.col + safe_cs;
                    if occupied.contains(&(cell.row, next_c))
                        || anchors.contains(&(cell.row, next_c))
                    {
                        break;
                    }
                    safe_cs += 1;
                }
                cell.col_span = safe_cs;

                // Trim row_span so the full (row..row+rs, col..col+safe_cs) rectangle is disjoint.
                let mut safe_rs = 1u16;
                'row_loop: while safe_rs < cell.row_span {
                    let next_r = cell.row + safe_rs;
                    for gc in cell.col..(cell.col + cell.col_span) {
                        if occupied.contains(&(next_r, gc)) || anchors.contains(&(next_r, gc)) {
                            break 'row_loop;
                        }
                    }
                    safe_rs += 1;
                }
                cell.row_span = safe_rs;

                if cell.col_span != orig_cs || cell.row_span != orig_rs {
                    report.fixes.push(AppliedFix::new(
                        "STR-013",
                        FixCategory::TableIntegrity,
                        &cell_loc,
                        format!(
                            "Trimmed overlapping cell span from ({orig_rs}x{orig_cs}) -> ({}x{})",
                            cell.row_span, cell.col_span
                        ),
                    ));
                }

                for gr in cell.row..(cell.row + cell.row_span) {
                    for gc in cell.col..(cell.col + cell.col_span) {
                        occupied.insert((gr, gc));
                    }
                }
            }
            for idx in remove_cells.into_iter().rev() {
                row.cells.remove(idx);
            }
        }

        // Mark missing table header row on multi-row data tables (A11Y-003 / GOV-006).
        let has_header = tbl.rows.iter().any(|r| r.cells.iter().any(|c| c.is_header));
        if tbl.rows.len() >= 2 && !has_header {
            if let Some(first_row) = tbl.rows.first_mut() {
                for cell in &mut first_row.cells {
                    cell.is_header = true;
                }
            }
            tbl.repeat_header = true;
            report.fixes.push(AppliedFix::new(
                "A11Y-003",
                FixCategory::TableIntegrity,
                tbl_loc,
                "Marked row 0 cells as table headers (is_header=true) and enabled repeat_header",
            ));
        } else if tbl.rows.len() >= 8 && !tbl.repeat_header {
            tbl.repeat_header = true;
            report.fixes.push(AppliedFix::new(
                "GOV-006",
                FixCategory::TableIntegrity,
                tbl_loc,
                "Enabled repeat_header=true for multi-page table (>= 8 rows)",
            ));
        }
    }

    // Recurse into table cells.
    for (ri, row) in tbl.rows.iter_mut().enumerate() {
        for (ci, cell) in row.cells.iter_mut().enumerate() {
            let cell_loc = format!("{tbl_loc}:r{ri}c{ci}");
            if opts.fix_dangling_refs
                && cell.border_fill_id != 0
                && !valid.border_fills.contains(&cell.border_fill_id)
            {
                let old = cell.border_fill_id;
                cell.border_fill_id = 0;
                report.fixes.push(AppliedFix::new(
                    "STR-004",
                    FixCategory::DanglingReference,
                    &cell_loc,
                    format!("Reset dangling TableCell border_fill_id={old} -> 0"),
                ));
            }
            let cell_bg = snapshot.effective_bf_bg(cell.border_fill_id, ColorRef::WHITE);
            let cell_w = cell.width.max(HwpUnit::from_mm(20.0));
            for (cpi, cp) in cell.paragraphs.iter_mut().enumerate() {
                fix_paragraph_recursive(
                    cp,
                    &format!("{cell_loc}:p{cpi}"),
                    cell_bg,
                    cell_w,
                    opts,
                    valid,
                    snapshot,
                    seen_bookmarks,
                    auto_bm_seq,
                    report,
                );
            }
        }
    }
}

fn fix_heading_hierarchy(doc: &mut Document, report: &mut AutoFixReport) {
    let mut prev_level: Option<u8> = None;
    let mut cloned_ps_cache: HashMap<(u16, u8), u16> = HashMap::new();

    for s_idx in 0..doc.sections.len() {
        let p_len = doc.sections[s_idx].paragraphs.len();
        for p_idx in 0..p_len {
            let (ps_id, is_empty) = {
                let p = &doc.sections[s_idx].paragraphs[p_idx];
                (p.para_shape_id, p.plain_text().trim().is_empty())
            };
            if is_empty {
                continue;
            }
            let ps = doc.doc_info.para_shape(ps_id);
            if ps.heading_kind != HeadingKind::Outline {
                continue;
            }

            let cur_level = ps.heading_level;
            let desired_level = match prev_level {
                None => {
                    if cur_level >= 2 {
                        1
                    } else {
                        cur_level
                    }
                }
                Some(prev) => {
                    if cur_level > prev.saturating_add(1) {
                        prev.saturating_add(1)
                    } else {
                        cur_level
                    }
                }
            };

            if desired_level != cur_level {
                let new_ps_id = *cloned_ps_cache
                    .entry((ps_id, desired_level))
                    .or_insert_with(|| {
                        let mut cloned = ps.clone();
                        cloned.heading_level = desired_level;
                        doc.doc_info.push_para_shape(cloned)
                    });
                doc.sections[s_idx].paragraphs[p_idx].para_shape_id = new_ps_id;
                report.fixes.push(AppliedFix::new(
                    "A11Y-002",
                    FixCategory::HeadingHierarchy,
                    format!("s{s_idx}:pi={p_idx}"),
                    format!(
                        "Normalized skipped heading level (level {cur_level} -> level {desired_level})"
                    ),
                ));
            }

            prev_level = Some(desired_level);
        }
    }
}

/// Convenience helper for applying default margins directly to a section's `PageDef`.
#[allow(dead_code)]
pub fn default_printable_margins() -> Margins {
    Margins {
        left: HwpUnit::from_mm(20.0),
        right: HwpUnit::from_mm(20.0),
        top: HwpUnit::from_mm(20.0),
        bottom: HwpUnit::from_mm(15.0),
    }
}
