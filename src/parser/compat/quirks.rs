//! Hancom Office version compatibility & quirk normalizer.
//!
//! Normalizes real-world Hancom version quirks across HWP 5.0.0.x (old CharShape /
//! ParaShape binary layouts), Hancom 2010 / 2014 / 2018 / 2020 / 2024 HWPX omitted
//! defaults, Hancom Private Use Area (`U+E0BC..=U+F8F7`) codepoints, broken 0-width
//! table columns, negative/extreme coordinates, and dangling registry IDs.

use crate::model::{
    DocInfo, Document, DocumentFormat, DocumentLossless, DocumentVersion, HeadingKind,
    InlineControl, LineSpacingKind, PageDef, Paragraph, Section, Table,
};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Hancom PUA range start (`U+E0BC`: Old Hangul Jamo & Hancom symbol PUA).
pub const HANCOM_PUA_START: u32 = 0xE0BC;
/// Hancom PUA range end (`U+F8F7`: Hancom extended symbols / Wingdings-Symbol PUA).
pub const HANCOM_PUA_END: u32 = 0xF8F7;

/// Maximum sane absolute coordinate in HWPUNIT (~1,388 inches / 35 meters).
pub const DEFAULT_MAX_COORDINATE_HWPUNIT: i32 = 10_000_000;
/// Minimum fallback column width when repairing broken 0-width table columns (~2.5 mm).
const MIN_REPAIRED_COL_WIDTH: i32 = 720;

/// Inferred Hancom Office producer era / compatibility tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HancomEra {
    /// Early HWP 5.0 (`5.0.0.x`..`5.0.2.4`, pre-attr2/attr3/strikeout-color era).
    Hwp500x,
    /// Hancom 2007 (`5.0.2.5`..`5.0.3.1`).
    Hwp2007,
    /// Hancom 2010 (`5.0.3.2`..`5.0.4.x` or HWPX `1.0`).
    Hwp2010,
    /// Hancom 2014 (`5.0.5.x` or HWPX `1.1` / `1.2`).
    Hwp2014,
    /// Hancom 2018 (`5.1.0.x` or HWPX `1.3`).
    Hwp2018,
    /// Hancom 2020/2022 (`5.1.1.0` or HWPX `1.4`).
    Hwp2020,
    /// Hancom 2024 / KS X 6101 (`5.1.1.1+` or HWPX `1.5+`).
    Hwp2024,
    /// Legacy HWP 3.x binary.
    Hwp3Legacy,
    /// HML / HWPML 2.x XML.
    Hml2x,
    Unknown,
}

/// Policy for handling Hancom PUA characters (`U+E0BC..=U+F8F7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PuaNormalizationMode {
    /// Count & report PUA characters without modifying text.
    Preserve,
    /// Map known Hancom/Symbol/Wingdings PUA symbols to standard Unicode equivalents;
    /// leave unmapped Old Hangul / proprietary glyphs intact.
    #[default]
    NormalizeSafeSymbols,
    /// Map known symbols and replace unmapped PUA codepoints in `U+E0BC..=U+F8F7` with `U+FFFD`.
    ReplaceUnmapped,
}

/// Configuration for [`normalize_document_quirks_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuirkOptions {
    pub normalize_old_hwp5_shapes: bool,
    pub fill_hwpx_omitted_defaults: bool,
    pub pua_mode: PuaNormalizationMode,
    pub repair_zero_width_table_columns: bool,
    pub clamp_extreme_coordinates: bool,
    pub repair_dangling_ids: bool,
    pub max_coordinate_hwpunit: i32,
}

impl Default for QuirkOptions {
    fn default() -> Self {
        Self {
            normalize_old_hwp5_shapes: true,
            fill_hwpx_omitted_defaults: true,
            pua_mode: PuaNormalizationMode::NormalizeSafeSymbols,
            repair_zero_width_table_columns: true,
            clamp_extreme_coordinates: true,
            repair_dangling_ids: true,
            max_coordinate_hwpunit: DEFAULT_MAX_COORDINATE_HWPUNIT,
        }
    }
}

/// Category of an individual quirk normalization adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuirkCategory {
    OldHwp5Layout,
    HwpxOmittedDefault,
    HancomPua,
    ZeroWidthTableColumn,
    ExtremeCoordinate,
    DanglingId,
}

/// One recorded quirk repair / normalization action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuirkAdjustment {
    pub category: QuirkCategory,
    pub location: String,
    pub detail: String,
}

/// Summary report returned by [`normalize_document_quirks`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuirkReport {
    pub detected_hancom_era: HancomEra,
    pub char_shapes_normalized: usize,
    pub para_shapes_normalized: usize,
    pub hwpx_defaults_filled: usize,
    pub pua_chars_detected: usize,
    pub pua_chars_normalized: usize,
    pub tables_repaired: usize,
    pub coordinates_clamped: usize,
    pub dangling_ids_repaired: usize,
    pub entries: Vec<QuirkAdjustment>,
}

impl QuirkReport {
    fn new(era: HancomEra) -> Self {
        Self {
            detected_hancom_era: era,
            char_shapes_normalized: 0,
            para_shapes_normalized: 0,
            hwpx_defaults_filled: 0,
            pua_chars_detected: 0,
            pua_chars_normalized: 0,
            tables_repaired: 0,
            coordinates_clamped: 0,
            dangling_ids_repaired: 0,
            entries: Vec::new(),
        }
    }

    pub fn total_adjustments(&self) -> usize {
        self.entries.len()
    }

    fn record(
        &mut self,
        category: QuirkCategory,
        location: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.entries.push(QuirkAdjustment {
            category,
            location: location.into(),
            detail: detail.into(),
        });
    }
}

/// Infer the producing [`HancomEra`] from format and version metadata.
pub fn detect_hancom_era(format: DocumentFormat, version: DocumentVersion) -> HancomEra {
    match format {
        DocumentFormat::Hwp3 => HancomEra::Hwp3Legacy,
        DocumentFormat::Hml => HancomEra::Hml2x,
        DocumentFormat::Hwp5 => {
            let tuple = (
                version.major,
                version.minor,
                version.build,
                version.revision,
            );
            if tuple < (5, 0, 2, 5) {
                HancomEra::Hwp500x
            } else if tuple < (5, 0, 3, 2) {
                HancomEra::Hwp2007
            } else if tuple < (5, 0, 5, 0) {
                HancomEra::Hwp2010
            } else if tuple < (5, 1, 0, 0) {
                HancomEra::Hwp2014
            } else if tuple < (5, 1, 1, 0) {
                HancomEra::Hwp2018
            } else if tuple == (5, 1, 1, 0) {
                HancomEra::Hwp2020
            } else {
                HancomEra::Hwp2024
            }
        }
        DocumentFormat::Hwpx => match (version.major, version.minor, version.build) {
            (1, 0, _) => HancomEra::Hwp2010,
            (1, 1..=2, _) => HancomEra::Hwp2014,
            (1, 3, _) | (5, 1, 0) => HancomEra::Hwp2018,
            (1, 4, _) => HancomEra::Hwp2020,
            (1, 5.., _) | (5, 1, 1..) | (2.., _, _) => HancomEra::Hwp2024,
            _ => HancomEra::Hwp2018,
        },
        DocumentFormat::Synthetic => HancomEra::Unknown,
    }
}

/// Normalize known Hancom version quirks in `doc` (and optional `lossless` envelope)
/// using default [`QuirkOptions`].
pub fn normalize_document_quirks(
    doc: &mut Document,
    lossless: Option<&mut DocumentLossless>,
) -> QuirkReport {
    normalize_document_quirks_with_options(doc, lossless, &QuirkOptions::default())
}

/// Normalize known Hancom version quirks with explicit [`QuirkOptions`].
pub fn normalize_document_quirks_with_options(
    doc: &mut Document,
    mut lossless: Option<&mut DocumentLossless>,
    options: &QuirkOptions,
) -> QuirkReport {
    let era = detect_hancom_era(doc.format, doc.version);
    let mut report = QuirkReport::new(era);

    // 1. Ensure core DocInfo registries are non-empty (HWPX/corrupt defaults).
    if options.fill_hwpx_omitted_defaults {
        ensure_non_empty_doc_info(&mut doc.doc_info, &mut report);
    }

    // 2. Normalize old HWP 5.0.0.x CharShape / ParaShape layouts & HWPX omitted defaults.
    if options.normalize_old_hwp5_shapes || options.fill_hwpx_omitted_defaults {
        normalize_char_and_para_shapes(doc, era, options, &mut report);
    }

    // 3. Repair dangling IDs inside DocInfo registries first.
    if options.repair_dangling_ids {
        repair_doc_info_dangling_ids(&mut doc.doc_info, &mut report);
    }

    // Precompute valid ID sets for fast O(1) section/paragraph repair.
    let valid_ids = ValidIdTables::from_doc_info(&doc.doc_info);

    // 4. Normalize summary text for Hancom PUA.
    normalize_string_pua(
        &mut doc.summary.title,
        "summary.title",
        options.pua_mode,
        &mut report,
    );
    normalize_string_pua(
        &mut doc.summary.subject,
        "summary.subject",
        options.pua_mode,
        &mut report,
    );
    normalize_string_pua(
        &mut doc.summary.author,
        "summary.author",
        options.pua_mode,
        &mut report,
    );
    normalize_string_pua(
        &mut doc.summary.keywords,
        "summary.keywords",
        options.pua_mode,
        &mut report,
    );

    // 5. Walk all sections: PageDef, coordinates, tables, paragraphs, headers/footers/master pages, PUA, dangling IDs.
    let max_coord = options.max_coordinate_hwpunit.max(100_000);
    for (sec_idx, sec) in doc.sections.iter_mut().enumerate() {
        normalize_section(sec, sec_idx, &valid_ids, options, max_coord, &mut report);
    }

    // 6. Synchronize optional `DocumentLossless` envelope if supplied.
    if let Some(ref mut ll) = lossless {
        normalize_lossless_envelope(ll, max_coord, &mut report);
    }

    report
}

fn ensure_non_empty_doc_info(info: &mut DocInfo, report: &mut QuirkReport) {
    let def = DocInfo::default();
    if info.fonts.is_empty() {
        info.fonts = def.fonts;
        report.hwpx_defaults_filled += 1;
        report.record(
            QuirkCategory::HwpxOmittedDefault,
            "doc_info.fonts",
            "Filled omitted default font table",
        );
    }
    if info.char_shapes.is_empty() {
        info.char_shapes = def.char_shapes;
        report.hwpx_defaults_filled += 1;
        report.record(
            QuirkCategory::HwpxOmittedDefault,
            "doc_info.char_shapes",
            "Filled omitted default char_shape[0]",
        );
    }
    if info.para_shapes.is_empty() {
        info.para_shapes = def.para_shapes;
        report.hwpx_defaults_filled += 1;
        report.record(
            QuirkCategory::HwpxOmittedDefault,
            "doc_info.para_shapes",
            "Filled omitted default para_shape[0]",
        );
    }
    if info.border_fills.is_empty() {
        info.border_fills = def.border_fills;
        report.hwpx_defaults_filled += 1;
        report.record(
            QuirkCategory::HwpxOmittedDefault,
            "doc_info.border_fills",
            "Filled omitted default border_fills",
        );
    }
    if info.tab_defs.is_empty() {
        info.tab_defs = def.tab_defs;
        report.hwpx_defaults_filled += 1;
        report.record(
            QuirkCategory::HwpxOmittedDefault,
            "doc_info.tab_defs",
            "Filled omitted default tab_defs",
        );
    }
    if info.styles.is_empty() {
        info.styles = def.styles;
        report.hwpx_defaults_filled += 1;
        report.record(
            QuirkCategory::HwpxOmittedDefault,
            "doc_info.styles",
            "Filled omitted default styles",
        );
    }
}

fn normalize_char_and_para_shapes(
    doc: &mut Document,
    era: HancomEra,
    options: &QuirkOptions,
    report: &mut QuirkReport,
) {
    let is_old_hwp5 = era == HancomEra::Hwp500x || era == HancomEra::Hwp2007;
    let is_hwpx = doc.format == DocumentFormat::Hwpx;
    let max_coord = options.max_coordinate_hwpunit.max(100_000);

    for (idx, cs) in doc.doc_info.char_shapes.iter_mut().enumerate() {
        let mut modified = false;
        let loc = format!("doc_info.char_shapes[{idx}]");

        if cs.base_size.raw() <= 0 || cs.base_size.raw() > 100_000 {
            cs.base_size = HwpUnit::from_pt(10.0);
            modified = true;
            if is_hwpx {
                report.hwpx_defaults_filled += 1;
                report.record(
                    QuirkCategory::HwpxOmittedDefault,
                    loc.clone(),
                    "Defaulted invalid/omitted char_shape base_size to 10pt (1000 HWPUNIT)",
                );
            } else {
                report.record(
                    QuirkCategory::OldHwp5Layout,
                    loc.clone(),
                    "Normalized invalid char_shape base_size to 10pt",
                );
            }
        }

        if cs.ratio_percent == 0 {
            cs.ratio_percent = 100;
            modified = true;
            if is_hwpx {
                report.hwpx_defaults_filled += 1;
            }
            report.record(
                if is_hwpx {
                    QuirkCategory::HwpxOmittedDefault
                } else {
                    QuirkCategory::OldHwp5Layout
                },
                loc.clone(),
                "Defaulted omitted ratio_percent 0 -> 100",
            );
        }

        let mut script_fixed = false;
        for i in 0..7 {
            if cs.ratios[i] == 0 {
                cs.ratios[i] = 100;
                script_fixed = true;
            }
            if cs.rel_sizes[i] == 0 {
                cs.rel_sizes[i] = 100;
                script_fixed = true;
            }
            let clamped_sp = cs.spacings[i].clamp(-50, 50);
            if clamped_sp != cs.spacings[i] {
                cs.spacings[i] = clamped_sp;
                script_fixed = true;
            }
            let clamped_off = cs.char_offsets[i].clamp(-100, 100);
            if clamped_off != cs.char_offsets[i] {
                cs.char_offsets[i] = clamped_off;
                script_fixed = true;
            }
        }
        if script_fixed {
            modified = true;
            if is_hwpx {
                report.hwpx_defaults_filled += 1;
            }
            report.record(
                if is_hwpx {
                    QuirkCategory::HwpxOmittedDefault
                } else {
                    QuirkCategory::OldHwp5Layout
                },
                loc.clone(),
                "Normalized per-script ratio/rel_size/spacing/offset defaults",
            );
        }

        // HWP 5.0.0.x (< 5.0.3.0) omitted strikeout_color field -> inherit text_color when active.
        if options.normalize_old_hwp5_shapes
            && is_old_hwp5
            && cs.strikeout
            && cs.strikeout_color == crate::units::ColorRef::BLACK
            && cs.text_color != crate::units::ColorRef::BLACK
        {
            cs.strikeout_color = cs.text_color;
            modified = true;
            report.record(
                QuirkCategory::OldHwp5Layout,
                loc.clone(),
                "Synced legacy pre-5.0.3.0 strikeout_color to text_color",
            );
        }

        if modified {
            report.char_shapes_normalized += 1;
        }
    }

    for (idx, ps) in doc.doc_info.para_shapes.iter_mut().enumerate() {
        let mut modified = false;
        let loc = format!("doc_info.para_shapes[{idx}]");

        if ps.line_spacing_kind == LineSpacingKind::Percent && ps.line_spacing_value <= 0 {
            ps.line_spacing_value = 160;
            modified = true;
            if is_hwpx {
                report.hwpx_defaults_filled += 1;
            }
            report.record(
                if is_old_hwp5 {
                    QuirkCategory::OldHwp5Layout
                } else {
                    QuirkCategory::HwpxOmittedDefault
                },
                loc.clone(),
                "Defaulted non-positive Percent line_spacing_value -> 160%",
            );
        }

        if ps.condense > 75 {
            ps.condense = 75;
            modified = true;
            report.record(
                QuirkCategory::OldHwp5Layout,
                loc.clone(),
                "Clamped para_shape condense percentage to max 75%",
            );
        }

        if options.clamp_extreme_coordinates {
            let clamped = clamp_para_shape_coords(ps, max_coord);
            if clamped > 0 {
                modified = true;
                report.coordinates_clamped += clamped;
                report.record(
                    QuirkCategory::ExtremeCoordinate,
                    loc,
                    format!("Clamped {clamped} extreme/negative paragraph margin/spacing value(s)"),
                );
            }
        }

        if modified {
            report.para_shapes_normalized += 1;
        }
    }
}

fn clamp_para_shape_coords(ps: &mut crate::model::ParaShape, max_coord: i32) -> usize {
    let mut n = 0usize;
    let fields: [(&mut HwpUnit, i32, i32); 5] = [
        (&mut ps.margin_left, 0, max_coord),
        (&mut ps.margin_right, 0, max_coord),
        (&mut ps.indent, -max_coord, max_coord),
        (&mut ps.space_before, 0, max_coord),
        (&mut ps.space_after, 0, max_coord),
    ];
    for (u, lo, hi) in fields {
        let clamped = u.raw().clamp(lo, hi);
        if clamped != u.raw() {
            *u = HwpUnit::new(clamped);
            n += 1;
        }
    }
    n
}

struct ValidIdTables {
    font_ids: HashSet<u16>,
    font_len: usize,
    default_font_id: u16,
    char_shape_ids: HashSet<u16>,
    char_shape_len: usize,
    default_char_shape_id: u16,
    para_shape_ids: HashSet<u16>,
    para_shape_len: usize,
    default_para_shape_id: u16,
    style_ids: HashSet<u16>,
    style_len: usize,
    default_style_id: u16,
    border_fill_ids: HashSet<u16>,
    border_fill_len: usize,
    default_border_fill_id: u16,
    tab_def_ids: HashSet<u16>,
    tab_def_len: usize,
    default_tab_def_id: u16,
    numbering_ids: HashSet<u16>,
    bullet_ids: HashSet<u16>,
    bin_item_ids: HashSet<u16>,
    default_bin_item_id: Option<u16>,
}

impl ValidIdTables {
    fn from_doc_info(info: &DocInfo) -> Self {
        let font_ids: HashSet<u16> = info.fonts.iter().map(|f| f.id).collect();
        let char_shape_ids: HashSet<u16> = info.char_shapes.iter().map(|c| c.id).collect();
        let para_shape_ids: HashSet<u16> = info.para_shapes.iter().map(|p| p.id).collect();
        let style_ids: HashSet<u16> = info.styles.iter().map(|s| s.id).collect();
        let border_fill_ids: HashSet<u16> = info.border_fills.iter().map(|b| b.id).collect();
        let tab_def_ids: HashSet<u16> = info.tab_defs.iter().map(|t| t.id).collect();
        let numbering_ids: HashSet<u16> = info.numberings.iter().map(|n| n.id).collect();
        let bullet_ids: HashSet<u16> = info.bullets.iter().map(|b| b.id).collect();
        let bin_item_ids: HashSet<u16> = info.bin_data.iter().map(|b| b.id).collect();

        Self {
            default_font_id: info.fonts.first().map(|f| f.id).unwrap_or(0),
            font_len: info.fonts.len(),
            font_ids,
            default_char_shape_id: info.char_shapes.first().map(|c| c.id).unwrap_or(0),
            char_shape_len: info.char_shapes.len(),
            char_shape_ids,
            default_para_shape_id: info.para_shapes.first().map(|p| p.id).unwrap_or(0),
            para_shape_len: info.para_shapes.len(),
            para_shape_ids,
            default_style_id: info.styles.first().map(|s| s.id).unwrap_or(0),
            style_len: info.styles.len(),
            style_ids,
            default_border_fill_id: info.border_fills.first().map(|b| b.id).unwrap_or(0),
            border_fill_len: info.border_fills.len(),
            border_fill_ids,
            default_tab_def_id: info.tab_defs.first().map(|t| t.id).unwrap_or(0),
            tab_def_len: info.tab_defs.len(),
            tab_def_ids,
            numbering_ids,
            bullet_ids,
            default_bin_item_id: info.bin_data.first().map(|b| b.id),
            bin_item_ids,
        }
    }

    fn is_valid_font(&self, id: u16) -> bool {
        self.font_ids.contains(&id) || usize::from(id) < self.font_len
    }

    fn is_valid_char_shape(&self, id: u16) -> bool {
        self.char_shape_ids.contains(&id) || usize::from(id) < self.char_shape_len
    }

    fn is_valid_para_shape(&self, id: u16) -> bool {
        self.para_shape_ids.contains(&id) || usize::from(id) < self.para_shape_len
    }

    fn is_valid_style(&self, id: u16) -> bool {
        self.style_ids.contains(&id) || usize::from(id) < self.style_len
    }

    fn is_valid_border_fill(&self, id: u16) -> bool {
        id == 0 || self.border_fill_ids.contains(&id) || usize::from(id) < self.border_fill_len
    }

    fn is_valid_tab_def(&self, id: u16) -> bool {
        self.tab_def_ids.contains(&id) || usize::from(id) < self.tab_def_len
    }
}

fn repair_doc_info_dangling_ids(info: &mut DocInfo, report: &mut QuirkReport) {
    let valid = ValidIdTables::from_doc_info(info);

    for (idx, cs) in info.char_shapes.iter_mut().enumerate() {
        for (slot, fid) in cs.font_ids.iter_mut().enumerate() {
            if !valid.is_valid_font(*fid) {
                let bad = *fid;
                *fid = valid.default_font_id;
                report.dangling_ids_repaired += 1;
                report.record(
                    QuirkCategory::DanglingId,
                    format!("doc_info.char_shapes[{idx}].font_ids[{slot}]"),
                    format!(
                        "Repaired dangling font_id {bad} -> {}",
                        valid.default_font_id
                    ),
                );
            }
        }
        if let Some(bf_id) = cs.border_fill_id
            && !valid.is_valid_border_fill(bf_id)
        {
            cs.border_fill_id = None;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("doc_info.char_shapes[{idx}].border_fill_id"),
                format!("Cleared dangling char_shape border_fill_id {bf_id}"),
            );
        }
    }

    for (idx, ps) in info.para_shapes.iter_mut().enumerate() {
        if !valid.is_valid_tab_def(ps.tab_def_id) {
            let bad = ps.tab_def_id;
            ps.tab_def_id = valid.default_tab_def_id;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("doc_info.para_shapes[{idx}].tab_def_id"),
                format!(
                    "Repaired dangling tab_def_id {bad} -> {}",
                    valid.default_tab_def_id
                ),
            );
        }
        if !valid.is_valid_border_fill(ps.border_fill_id) {
            let bad = ps.border_fill_id;
            ps.border_fill_id = valid.default_border_fill_id;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("doc_info.para_shapes[{idx}].border_fill_id"),
                format!(
                    "Repaired dangling border_fill_id {bad} -> {}",
                    valid.default_border_fill_id
                ),
            );
        }
        match ps.heading_kind {
            HeadingKind::Outline | HeadingKind::Number => {
                if ps.heading_id > 0
                    && !valid.numbering_ids.is_empty()
                    && !valid.numbering_ids.contains(&ps.heading_id)
                {
                    let bad = ps.heading_id;
                    ps.heading_id = *valid.numbering_ids.iter().min().unwrap_or(&0);
                    report.dangling_ids_repaired += 1;
                    report.record(
                        QuirkCategory::DanglingId,
                        format!("doc_info.para_shapes[{idx}].heading_id"),
                        format!(
                            "Repaired dangling numbering heading_id {bad} -> {}",
                            ps.heading_id
                        ),
                    );
                }
            }
            HeadingKind::Bullet => {
                if ps.heading_id > 0
                    && !valid.bullet_ids.is_empty()
                    && !valid.bullet_ids.contains(&ps.heading_id)
                {
                    let bad = ps.heading_id;
                    ps.heading_id = *valid.bullet_ids.iter().min().unwrap_or(&0);
                    report.dangling_ids_repaired += 1;
                    report.record(
                        QuirkCategory::DanglingId,
                        format!("doc_info.para_shapes[{idx}].heading_id"),
                        format!(
                            "Repaired dangling bullet heading_id {bad} -> {}",
                            ps.heading_id
                        ),
                    );
                }
            }
            HeadingKind::None => {}
        }
    }

    for (idx, st) in info.styles.iter_mut().enumerate() {
        if !valid.is_valid_para_shape(st.para_shape_id) {
            let bad = st.para_shape_id;
            st.para_shape_id = valid.default_para_shape_id;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("doc_info.styles[{idx}].para_shape_id"),
                format!(
                    "Repaired dangling style para_shape_id {bad} -> {}",
                    valid.default_para_shape_id
                ),
            );
        }
        if !valid.is_valid_char_shape(st.char_shape_id) {
            let bad = st.char_shape_id;
            st.char_shape_id = valid.default_char_shape_id;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("doc_info.styles[{idx}].char_shape_id"),
                format!(
                    "Repaired dangling style char_shape_id {bad} -> {}",
                    valid.default_char_shape_id
                ),
            );
        }
    }
}

fn normalize_section(
    sec: &mut Section,
    sec_idx: usize,
    valid: &ValidIdTables,
    options: &QuirkOptions,
    max_coord: i32,
    report: &mut QuirkReport,
) {
    // 1. PageDef defaults & coordinate clamping
    normalize_page_def(&mut sec.page_def, sec_idx, options, max_coord, report);
    let content_width = sec.page_def.content_width().max(HwpUnit::from_mm(40.0));

    // 2. ColumnDef sanity
    if sec.column_def.count == 0 {
        sec.column_def.count = 1;
        report.hwpx_defaults_filled += 1;
    }
    if options.clamp_extreme_coordinates && sec.column_def.gap.raw() < 0 {
        sec.column_def.gap = HwpUnit::ZERO;
        report.coordinates_clamped += 1;
    }

    // 3. Body paragraphs
    for (p_idx, p) in sec.paragraphs.iter_mut().enumerate() {
        let loc = format!("sections[{sec_idx}].paragraphs[{p_idx}]");
        normalize_paragraph(p, &loc, content_width, valid, options, max_coord, report);
    }

    // 4. Headers, footers, master pages
    for (h_idx, hf) in sec.headers.iter_mut().enumerate() {
        for (p_idx, p) in hf.paragraphs.iter_mut().enumerate() {
            let loc = format!("sections[{sec_idx}].headers[{h_idx}].paragraphs[{p_idx}]");
            normalize_paragraph(p, &loc, content_width, valid, options, max_coord, report);
        }
    }
    for (f_idx, hf) in sec.footers.iter_mut().enumerate() {
        for (p_idx, p) in hf.paragraphs.iter_mut().enumerate() {
            let loc = format!("sections[{sec_idx}].footers[{f_idx}].paragraphs[{p_idx}]");
            normalize_paragraph(p, &loc, content_width, valid, options, max_coord, report);
        }
    }
    for (m_idx, mp) in sec.master_pages.iter_mut().enumerate() {
        for (p_idx, p) in mp.paragraphs.iter_mut().enumerate() {
            let loc = format!("sections[{sec_idx}].master_pages[{m_idx}].paragraphs[{p_idx}]");
            normalize_paragraph(p, &loc, content_width, valid, options, max_coord, report);
        }
    }
}

fn normalize_page_def(
    pd: &mut PageDef,
    sec_idx: usize,
    options: &QuirkOptions,
    max_coord: i32,
    report: &mut QuirkReport,
) {
    let loc = format!("sections[{sec_idx}].page_def");
    if (options.fill_hwpx_omitted_defaults || options.clamp_extreme_coordinates)
        && (pd.width.raw() <= 0 || pd.width.raw() > max_coord)
    {
        pd.width = HwpUnit::A4_WIDTH;
        report.coordinates_clamped += 1;
        report.record(
            QuirkCategory::ExtremeCoordinate,
            loc.clone(),
            "Reset degenerate page width to A4 (59528 HWPUNIT)",
        );
    }
    if (options.fill_hwpx_omitted_defaults || options.clamp_extreme_coordinates)
        && (pd.height.raw() <= 0 || pd.height.raw() > max_coord)
    {
        pd.height = HwpUnit::A4_HEIGHT;
        report.coordinates_clamped += 1;
        report.record(
            QuirkCategory::ExtremeCoordinate,
            loc.clone(),
            "Reset degenerate page height to A4 (84188 HWPUNIT)",
        );
    }

    if options.clamp_extreme_coordinates {
        let eff_w = pd.effective_width().raw();
        let eff_h = pd.effective_height().raw();
        let max_horiz = (eff_w / 2).saturating_sub(MIN_REPAIRED_COL_WIDTH).max(0);
        let max_vert = (eff_h / 2).saturating_sub(MIN_REPAIRED_COL_WIDTH).max(0);

        for (m, hi) in [
            (&mut pd.margins.left, max_horiz),
            (&mut pd.margins.right, max_horiz),
            (&mut pd.margins.top, max_vert),
            (&mut pd.margins.bottom, max_vert),
            (&mut pd.header_margin, max_vert),
            (&mut pd.footer_margin, max_vert),
            (&mut pd.gutter, max_horiz),
        ] {
            let clamped = m.raw().clamp(0, hi);
            if clamped != m.raw() {
                *m = HwpUnit::new(clamped);
                report.coordinates_clamped += 1;
                report.record(
                    QuirkCategory::ExtremeCoordinate,
                    loc.clone(),
                    format!("Clamped out-of-range page margin to {clamped}"),
                );
            }
        }
    }
}

fn normalize_paragraph(
    p: &mut Paragraph,
    loc: &str,
    content_width: HwpUnit,
    valid: &ValidIdTables,
    options: &QuirkOptions,
    max_coord: i32,
    report: &mut QuirkReport,
) {
    if options.repair_dangling_ids {
        if !valid.is_valid_para_shape(p.para_shape_id) {
            let bad = p.para_shape_id;
            p.para_shape_id = valid.default_para_shape_id;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("{loc}.para_shape_id"),
                format!(
                    "Repaired dangling para_shape_id {bad} -> {}",
                    valid.default_para_shape_id
                ),
            );
        }
        if !valid.is_valid_style(p.style_id) {
            let bad = p.style_id;
            p.style_id = valid.default_style_id;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("{loc}.style_id"),
                format!(
                    "Repaired dangling style_id {bad} -> {}",
                    valid.default_style_id
                ),
            );
        }
    }

    if options.clamp_extreme_coordinates {
        for seg in &mut p.line_segs {
            let clamp_i = |u: &mut HwpUnit, lo: i32, hi: i32| -> bool {
                let c = u.raw().clamp(lo, hi);
                if c != u.raw() {
                    *u = HwpUnit::new(c);
                    true
                } else {
                    false
                }
            };
            let mut hit = 0usize;
            hit += usize::from(clamp_i(&mut seg.vpos, 0, max_coord));
            hit += usize::from(clamp_i(&mut seg.line_height, 0, max_coord));
            hit += usize::from(clamp_i(&mut seg.text_height, 0, max_coord));
            hit += usize::from(clamp_i(&mut seg.segment_width, 0, max_coord));
            hit += usize::from(clamp_i(&mut seg.column_start_x, -max_coord, max_coord));
            if hit > 0 {
                report.coordinates_clamped += hit;
                report.record(
                    QuirkCategory::ExtremeCoordinate,
                    format!("{loc}.line_segs"),
                    format!("Clamped {hit} out-of-bounds LineSeg coordinate(s)"),
                );
            }
        }
    }

    for (r_idx, run) in p.runs.iter_mut().enumerate() {
        let rloc = format!("{loc}.runs[{r_idx}]");
        if options.repair_dangling_ids && !valid.is_valid_char_shape(run.char_shape_id) {
            let bad = run.char_shape_id;
            run.char_shape_id = valid.default_char_shape_id;
            report.dangling_ids_repaired += 1;
            report.record(
                QuirkCategory::DanglingId,
                format!("{rloc}.char_shape_id"),
                format!(
                    "Repaired dangling char_shape_id {bad} -> {}",
                    valid.default_char_shape_id
                ),
            );
        }

        normalize_string_pua(&mut run.text, &rloc, options.pua_mode, report);

        if let Some(ctrl) = &mut run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    normalize_table(
                        tbl,
                        &format!("{rloc}.table"),
                        content_width,
                        valid,
                        options,
                        max_coord,
                        report,
                    );
                }
                InlineControl::Picture(pic) => {
                    if options.clamp_extreme_coordinates {
                        clamp_dim_pair(
                            &mut pic.width,
                            &mut pic.height,
                            max_coord,
                            &format!("{rloc}.picture"),
                            report,
                        );
                    }
                    if options.repair_dangling_ids
                        && !valid.bin_item_ids.is_empty()
                        && !valid.bin_item_ids.contains(&pic.bin_item_id)
                        && let Some(fallback_id) = valid.default_bin_item_id
                    {
                        let bad = pic.bin_item_id;
                        pic.bin_item_id = fallback_id;
                        report.dangling_ids_repaired += 1;
                        report.record(
                            QuirkCategory::DanglingId,
                            format!("{rloc}.picture.bin_item_id"),
                            format!("Repaired dangling bin_item_id {bad} -> {fallback_id}"),
                        );
                    }
                    normalize_string_pua(
                        &mut pic.alt_text,
                        &format!("{rloc}.picture.alt_text"),
                        options.pua_mode,
                        report,
                    );
                }
                InlineControl::Emf(emf) => {
                    if options.clamp_extreme_coordinates {
                        clamp_dim_pair(
                            &mut emf.width,
                            &mut emf.height,
                            max_coord,
                            &format!("{rloc}.emf"),
                            report,
                        );
                    }
                    if options.repair_dangling_ids
                        && !valid.bin_item_ids.is_empty()
                        && !valid.bin_item_ids.contains(&emf.bin_item_id)
                        && let Some(fallback_id) = valid.default_bin_item_id
                    {
                        let bad = emf.bin_item_id;
                        emf.bin_item_id = fallback_id;
                        report.dangling_ids_repaired += 1;
                        report.record(
                            QuirkCategory::DanglingId,
                            format!("{rloc}.emf.bin_item_id"),
                            format!("Repaired dangling bin_item_id {bad} -> {fallback_id}"),
                        );
                    }
                }
                InlineControl::Equation(eq) => {
                    if options.fill_hwpx_omitted_defaults && eq.base_size.raw() <= 0 {
                        eq.base_size = HwpUnit::from_pt(11.0);
                        report.hwpx_defaults_filled += 1;
                        report.record(
                            QuirkCategory::HwpxOmittedDefault,
                            format!("{rloc}.equation.base_size"),
                            "Defaulted omitted equation base_size -> 11pt",
                        );
                    }
                    if options.clamp_extreme_coordinates {
                        clamp_dim_pair(
                            &mut eq.width,
                            &mut eq.height,
                            max_coord,
                            &format!("{rloc}.equation"),
                            report,
                        );
                    }
                }
                InlineControl::Shape(sh) => {
                    if options.clamp_extreme_coordinates {
                        clamp_dim_pair(
                            &mut sh.width,
                            &mut sh.height,
                            max_coord,
                            &format!("{rloc}.shape"),
                            report,
                        );
                        let ox = sh.x_offset.raw().clamp(-max_coord, max_coord);
                        let oy = sh.y_offset.raw().clamp(-max_coord, max_coord);
                        if ox != sh.x_offset.raw() || oy != sh.y_offset.raw() {
                            sh.x_offset = HwpUnit::new(ox);
                            sh.y_offset = HwpUnit::new(oy);
                            report.coordinates_clamped += 1;
                            report.record(
                                QuirkCategory::ExtremeCoordinate,
                                format!("{rloc}.shape.offset"),
                                "Clamped extreme shape offset",
                            );
                        }
                        for (px, py) in &mut sh.points {
                            let cx = px.raw().clamp(-max_coord, max_coord);
                            let cy = py.raw().clamp(-max_coord, max_coord);
                            if cx != px.raw() || cy != py.raw() {
                                *px = HwpUnit::new(cx);
                                *py = HwpUnit::new(cy);
                                report.coordinates_clamped += 1;
                            }
                        }
                    }
                    for (sp_idx, sp) in sh.paragraphs.iter_mut().enumerate() {
                        normalize_paragraph(
                            sp,
                            &format!("{rloc}.shape.paragraphs[{sp_idx}]"),
                            sh.width.max(HwpUnit::from_mm(20.0)),
                            valid,
                            options,
                            max_coord,
                            report,
                        );
                    }
                }
                InlineControl::TextBox(tb) => {
                    if options.clamp_extreme_coordinates {
                        clamp_dim_pair(
                            &mut tb.width,
                            &mut tb.height,
                            max_coord,
                            &format!("{rloc}.textbox"),
                            report,
                        );
                    }
                    if options.repair_dangling_ids && !valid.is_valid_border_fill(tb.border_fill_id)
                    {
                        let bad = tb.border_fill_id;
                        tb.border_fill_id = valid.default_border_fill_id;
                        report.dangling_ids_repaired += 1;
                        report.record(
                            QuirkCategory::DanglingId,
                            format!("{rloc}.textbox.border_fill_id"),
                            format!(
                                "Repaired dangling textbox border_fill_id {bad} -> {}",
                                valid.default_border_fill_id
                            ),
                        );
                    }
                    for (tp_idx, tp) in tb.paragraphs.iter_mut().enumerate() {
                        normalize_paragraph(
                            tp,
                            &format!("{rloc}.textbox.paragraphs[{tp_idx}]"),
                            tb.width.max(HwpUnit::from_mm(20.0)),
                            valid,
                            options,
                            max_coord,
                            report,
                        );
                    }
                }
                InlineControl::Field(f) => {
                    normalize_string_pua(
                        &mut f.text,
                        &format!("{rloc}.field.text"),
                        options.pua_mode,
                        report,
                    );
                    normalize_string_pua(
                        &mut f.instruction,
                        &format!("{rloc}.field.instruction"),
                        options.pua_mode,
                        report,
                    );
                }
                InlineControl::Footnote(fn_obj) => {
                    for (fp_idx, fp) in fn_obj.paragraphs.iter_mut().enumerate() {
                        normalize_paragraph(
                            fp,
                            &format!("{rloc}.footnote.paragraphs[{fp_idx}]"),
                            content_width,
                            valid,
                            options,
                            max_coord,
                            report,
                        );
                    }
                }
                InlineControl::Chart(ch) => {
                    if options.clamp_extreme_coordinates {
                        clamp_dim_pair(
                            &mut ch.width,
                            &mut ch.height,
                            max_coord,
                            &format!("{rloc}.chart"),
                            report,
                        );
                    }
                    normalize_string_pua(
                        &mut ch.title,
                        &format!("{rloc}.chart.title"),
                        options.pua_mode,
                        report,
                    );
                }
                InlineControl::Tab
                | InlineControl::LineBreak
                | InlineControl::PageBreak
                | InlineControl::ColumnBreak => {}
            }
        }
    }
}

fn normalize_table(
    tbl: &mut Table,
    loc: &str,
    available_width: HwpUnit,
    valid: &ValidIdTables,
    options: &QuirkOptions,
    max_coord: i32,
    report: &mut QuirkReport,
) {
    let mut table_repaired = false;

    if options.repair_dangling_ids && !valid.is_valid_border_fill(tbl.border_fill_id) {
        let bad = tbl.border_fill_id;
        tbl.border_fill_id = valid.default_border_fill_id;
        report.dangling_ids_repaired += 1;
        report.record(
            QuirkCategory::DanglingId,
            format!("{loc}.border_fill_id"),
            format!(
                "Repaired dangling table border_fill_id {bad} -> {}",
                valid.default_border_fill_id
            ),
        );
    }

    if options.clamp_extreme_coordinates {
        if tbl.height.raw() < 0 || tbl.height.raw() > max_coord {
            tbl.height = HwpUnit::new(tbl.height.raw().clamp(0, max_coord));
            report.coordinates_clamped += 1;
            report.record(
                QuirkCategory::ExtremeCoordinate,
                format!("{loc}.height"),
                "Clamped negative/extreme table height",
            );
        }
        if tbl.cell_spacing.raw() < 0 || tbl.cell_spacing.raw() > max_coord {
            tbl.cell_spacing = HwpUnit::new(tbl.cell_spacing.raw().clamp(0, max_coord));
            report.coordinates_clamped += 1;
        }
    }

    if options.repair_zero_width_table_columns {
        if tbl.row_count as usize != tbl.rows.len() && !tbl.rows.is_empty() {
            tbl.row_count = tbl.rows.len() as u16;
            table_repaired = true;
        }
        let inferred_cols = tbl
            .rows
            .iter()
            .map(|r| r.cells.iter().map(|c| c.col_span.max(1)).sum::<u16>())
            .max()
            .unwrap_or(1)
            .max(1);
        if tbl.col_count == 0 || tbl.col_count < inferred_cols {
            tbl.col_count = inferred_cols;
            table_repaired = true;
        }

        let target_w = if tbl.width.raw() <= 0 || tbl.width.raw() > max_coord {
            let fallback = available_width
                .raw()
                .clamp(MIN_REPAIRED_COL_WIDTH, max_coord);
            tbl.width = HwpUnit::new(fallback);
            table_repaired = true;
            report.record(
                QuirkCategory::ZeroWidthTableColumn,
                format!("{loc}.width"),
                format!("Repaired broken table width -> {fallback} HWPUNIT"),
            );
            fallback
        } else {
            tbl.width.raw()
        };

        // Repair each row's 0-width / negative-width cells & degenerate spans.
        for (r_idx, row) in tbl.rows.iter_mut().enumerate() {
            let mut zero_indices: Vec<usize> = Vec::new();
            let mut known_width_sum: i64 = 0;

            for (c_idx, cell) in row.cells.iter_mut().enumerate() {
                if cell.col_span == 0 {
                    cell.col_span = 1;
                    table_repaired = true;
                }
                if cell.row_span == 0 {
                    cell.row_span = 1;
                    table_repaired = true;
                }
                if cell.width.raw() <= 0 || cell.width.raw() > max_coord {
                    zero_indices.push(c_idx);
                } else {
                    known_width_sum += i64::from(cell.width.raw());
                }
                if options.clamp_extreme_coordinates
                    && (cell.height.raw() < 0 || cell.height.raw() > max_coord)
                {
                    cell.height = HwpUnit::new(cell.height.raw().clamp(0, max_coord));
                    report.coordinates_clamped += 1;
                }
            }

            if !zero_indices.is_empty() {
                let remaining = (i64::from(target_w) - known_width_sum).max(0);
                let total_zero_spans: i64 = zero_indices
                    .iter()
                    .map(|&idx| i64::from(row.cells[idx].col_span.max(1)))
                    .sum::<i64>()
                    .max(1);
                let unit_w = ((remaining / total_zero_spans) as i32)
                    .max(MIN_REPAIRED_COL_WIDTH)
                    .min(max_coord);

                for idx in zero_indices {
                    let span = i32::from(row.cells[idx].col_span.max(1));
                    let new_w = unit_w.saturating_mul(span).min(max_coord);
                    row.cells[idx].width = HwpUnit::new(new_w);
                    table_repaired = true;
                    report.record(
                        QuirkCategory::ZeroWidthTableColumn,
                        format!("{loc}.rows[{r_idx}].cells[{idx}].width"),
                        format!("Repaired 0/invalid cell width -> {new_w} HWPUNIT"),
                    );
                }
            }
        }
    }

    // Recurse into every cell's paragraphs & nested tables!
    for (r_idx, row) in tbl.rows.iter_mut().enumerate() {
        for (c_idx, cell) in row.cells.iter_mut().enumerate() {
            if options.repair_dangling_ids && !valid.is_valid_border_fill(cell.border_fill_id) {
                let bad = cell.border_fill_id;
                cell.border_fill_id = valid.default_border_fill_id;
                report.dangling_ids_repaired += 1;
                report.record(
                    QuirkCategory::DanglingId,
                    format!("{loc}.rows[{r_idx}].cells[{c_idx}].border_fill_id"),
                    format!(
                        "Repaired dangling cell border_fill_id {bad} -> {}",
                        valid.default_border_fill_id
                    ),
                );
            }
            let cell_w = cell.width.max(HwpUnit::new(MIN_REPAIRED_COL_WIDTH));
            for (p_idx, p) in cell.paragraphs.iter_mut().enumerate() {
                normalize_paragraph(
                    p,
                    &format!("{loc}.rows[{r_idx}].cells[{c_idx}].paragraphs[{p_idx}]"),
                    cell_w,
                    valid,
                    options,
                    max_coord,
                    report,
                );
            }
        }
    }

    if table_repaired {
        report.tables_repaired += 1;
    }
}

fn clamp_dim_pair(
    w: &mut HwpUnit,
    h: &mut HwpUnit,
    max_coord: i32,
    loc: &str,
    report: &mut QuirkReport,
) {
    let cw = w.raw().clamp(0, max_coord);
    let ch = h.raw().clamp(0, max_coord);
    if cw != w.raw() {
        *w = HwpUnit::new(cw);
        report.coordinates_clamped += 1;
        report.record(
            QuirkCategory::ExtremeCoordinate,
            format!("{loc}.width"),
            format!("Clamped negative/extreme width -> {cw}"),
        );
    }
    if ch != h.raw() {
        *h = HwpUnit::new(ch);
        report.coordinates_clamped += 1;
        report.record(
            QuirkCategory::ExtremeCoordinate,
            format!("{loc}.height"),
            format!("Clamped negative/extreme height -> {ch}"),
        );
    }
}

fn normalize_lossless_envelope(
    ll: &mut DocumentLossless,
    max_coord: i32,
    report: &mut QuirkReport,
) {
    for (idx, sdef) in ll.section_defs.iter_mut() {
        if sdef.page_def.page.width.raw() <= 0 || sdef.page_def.page.width.raw() > max_coord {
            sdef.page_def.page.width = HwpUnit::A4_WIDTH;
            report.coordinates_clamped += 1;
            report.record(
                QuirkCategory::ExtremeCoordinate,
                format!("lossless.section_defs[{idx}].page_def.width"),
                "Clamped lossless SectionDef width to A4",
            );
        }
        if sdef.page_def.page.height.raw() <= 0 || sdef.page_def.page.height.raw() > max_coord {
            sdef.page_def.page.height = HwpUnit::A4_HEIGHT;
            report.coordinates_clamped += 1;
            report.record(
                QuirkCategory::ExtremeCoordinate,
                format!("lossless.section_defs[{idx}].page_def.height"),
                "Clamped lossless SectionDef height to A4",
            );
        }
    }
    for (tid, rtbl) in ll.rich_tables.iter_mut() {
        if rtbl.common.width.raw() < 0 || rtbl.common.width.raw() > max_coord {
            rtbl.common.width = HwpUnit::new(rtbl.common.width.raw().clamp(0, max_coord));
            report.coordinates_clamped += 1;
            report.record(
                QuirkCategory::ExtremeCoordinate,
                format!("lossless.rich_tables[{tid}].common.width"),
                "Clamped lossless RichTable width",
            );
        }
    }
}

// ── Hancom PUA (`U+E0BC..=U+F8F7`) Detection & Normalization ────────────────

/// Returns `true` if `ch` lies within the Hancom Private Use Area (`U+E0BC..=U+F8F7`).
#[inline]
pub const fn is_hancom_pua(ch: char) -> bool {
    let cp = ch as u32;
    cp >= HANCOM_PUA_START && cp <= HANCOM_PUA_END
}

/// Map well-known Hancom / Symbol / Wingdings PUA codepoints (`U+E0BC..=U+F8F7`) to
/// standard Unicode equivalents. Returns `None` for Old Hangul / unmapped private glyphs.
#[inline]
pub const fn map_hancom_pua_char(ch: char) -> Option<char> {
    match ch as u32 {
        // Wingdings / Symbol font PUA mappings commonly emitted by Hancom Office bullets & formulas
        0xF020 => Some(' '),
        0xF021 => Some('!'),
        0xF022 => Some('∀'),
        0xF024 => Some('∃'),
        0xF02A => Some('∗'),
        0xF02B => Some('+'),
        0xF02D => Some('-'),
        0xF03D => Some('='),
        0xF06C | 0xF0B7 => Some('•'),
        0xF06E | 0xF0A7 => Some('▪'),
        0xF06F | 0xF0A8 | 0xF071 => Some('□'),
        0xF070 => Some('▫'),
        0xF075 | 0xF076 => Some('❖'),
        0xF077 => Some('◆'),
        0xF0A3 => Some('≤'),
        0xF0A5 => Some('∞'),
        0xF0AB => Some('↔'),
        0xF0AC => Some('←'),
        0xF0AD => Some('↑'),
        0xF0AE => Some('→'),
        0xF0AF => Some('↓'),
        0xF0B0 => Some('°'),
        0xF0B1 => Some('±'),
        0xF0B3 => Some('≥'),
        0xF0B4 => Some('×'),
        0xF0B5 => Some('∝'),
        0xF0B6 => Some('∂'),
        0xF0B8 => Some('÷'),
        0xF0B9 => Some('≠'),
        0xF0BA => Some('≡'),
        0xF0BB => Some('≈'),
        0xF0BC => Some('…'),
        0xF0C5 => Some('⊕'),
        0xF0C7 => Some('∩'),
        0xF0C8 => Some('∪'),
        0xF0CC => Some('⊂'),
        0xF0CD => Some('⊆'),
        0xF0CE => Some('∈'),
        0xF0CF => Some('∉'),
        0xF0D0 => Some('∠'),
        0xF0D6 => Some('√'),
        0xF0D8 => Some('➢'),
        0xF0D9 => Some('∧'),
        0xF0DA => Some('∨'),
        0xF0DB => Some('⇔'),
        0xF0DC => Some('⇐'),
        0xF0DE => Some('⇒'),
        0xF0E0 => Some('◊'),
        0xF0FB => Some('✗'),
        0xF0FC => Some('✓'),
        0xF0FD => Some('☒'),
        0xF0FE => Some('☑'),
        // Hancom legacy bullet/checkbox PUA symbols in U+F700..=U+F8F7
        0xF8F0 => Some('•'),
        0xF8F1 => Some('◦'),
        0xF8F2 => Some('▪'),
        0xF8F3 => Some('▫'),
        _ => None,
    }
}

fn normalize_string_pua(
    s: &mut String,
    loc: &str,
    mode: PuaNormalizationMode,
    report: &mut QuirkReport,
) {
    if s.is_ascii() {
        return;
    }
    let mut detected = 0usize;
    for ch in s.chars() {
        if is_hancom_pua(ch) {
            detected += 1;
        }
    }
    if detected == 0 {
        return;
    }
    report.pua_chars_detected += detected;
    if mode == PuaNormalizationMode::Preserve {
        return;
    }

    let mut normalized = 0usize;
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if is_hancom_pua(ch) {
            if let Some(mapped) = map_hancom_pua_char(ch) {
                out.push(mapped);
                normalized += 1;
            } else if mode == PuaNormalizationMode::ReplaceUnmapped {
                out.push('\u{FFFD}');
                normalized += 1;
            } else {
                out.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    if normalized > 0 {
        *s = out;
        report.pua_chars_normalized += normalized;
        report.record(
            QuirkCategory::HancomPua,
            loc,
            format!("Normalized {normalized} of {detected} Hancom PUA character(s)"),
        );
    }
}
