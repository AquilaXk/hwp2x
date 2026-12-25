//! Legacy Hancom Font Metric & Substitution Matrix and Cross-Version `CompatReport` Diff Engine (`font_compat`).
//!
//! Provides:
//! - [`HANCOM_FONT_MATRIX`]: 25 canonical Korean / Hancom / Latin typefaces (`함초롬바탕`,
//!   `함초롬돋움`, `바탕`, `바탕체`, `돋움`, `돋움체`, `굴림`, `굴림체`, `궁서`, `궁서체`,
//!   `맑은 고딕`, `신명조`, `휴먼명조`, `휴먼고딕`, `HY견고딕`, `HY견명조`, `HY중고딕`,
//!   `HY헤드라인M`, `한컴바탕`, `한컴돋움`, `나눔명조`, `나눔고딕`, `Times New Roman`,
//!   `Arial`, `D2Coding`) with exact em-box, ascent, descent, line-gap, x-height, cap-height,
//!   average CJK/Latin/space advance permille ratios, and open-source / legacy substitutes.
//! - [`synthetic_style_factors`]: Version-accurate faux-bold advance widening and synthetic
//!   oblique shear angles (`16°` legacy HWP 97–2007 vs `12°` HWP 2010–2024 vs `atan(0.2)`
//!   KS X 6101).
//! - [`estimate_run_width_hwp`]: Deterministic integer HWPUNIT run-width estimator honoring
//!   per-script `ratios`, `spacings`, `use_font_space`, CJK punctuation compression, and faux bold.
//! - [`diff_document_versions`] -> [`CompatReport`]: Full document-wide compatibility auditor
//!   diffing two [`HancomEngineVersion`] targets across fonts, line heights, tabs/indents,
//!   table borders, nested tables, footnotes, and headers/footers.

use crate::model::{
    CharShape, Document, FootnoteShape, InlineControl, RichBorderEdge, ScriptGroup,
};
use crate::renderer::hancom_rules::compat_matrix::line_metrics::{
    FontVerticalMetricsHwp, round_div_i64, scale_permille, solve_paragraph_metrics_from_model,
};
use crate::renderer::hancom_rules::compat_matrix::tab_indent::{
    resolve_hanging_indent, resolve_next_tab_stop,
};
use crate::renderer::hancom_rules::compat_matrix::table_float_quirks::{
    BorderEdgeSide, BorderResolveInput, clamp_nested_table_margins, resolve_shared_cell_border,
    solve_footnote_separator, solve_header_footer_overlap,
};
use crate::renderer::hancom_rules::compat_matrix::{
    CompatCategory, CompatProfile, CompatSeverity, HancomEngineVersion, QuirkFlags,
};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};

/// Typographic family classification for substitution and metric fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FontCategory {
    SerifBatang,
    SansDotum,
    RoundedGulim,
    CalligraphicGungsuh,
    Headline,
    Monospace,
    LatinSerif,
    LatinSans,
    Symbol,
}

/// Static metric & substitution specification for a known Hancom / Korean / Latin font.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HancomFontMetricsEntry {
    pub canonical_name: &'static str,
    pub aliases: &'static [&'static str],
    pub category: FontCategory,
    pub introduced_version: HancomEngineVersion,
    pub units_per_em: u16,
    /// Typographic ascent in permille of em (`ascent / em * 1000`).
    pub ascent_permille: i32,
    /// Positive typographic descent magnitude in permille of em.
    pub descent_permille: i32,
    /// External leading / OS/2 lineGap in permille of em.
    pub line_gap_permille: i32,
    /// Lowercase x-height in permille of em.
    pub x_height_permille: i32,
    /// Uppercase cap-height in permille of em.
    pub cap_height_permille: i32,
    /// Average East Asian fullwidth syllable advance in permille of em.
    pub avg_cjk_advance_permille: i32,
    /// Average proportional Latin glyph advance in permille of em.
    pub avg_latin_advance_permille: i32,
    /// Native `U+0020` space advance in permille of em.
    pub space_advance_permille: i32,
    /// Recommended clean open-source substitute font name.
    pub open_source_substitute: &'static str,
    /// Closest legacy Hancom / Windows equivalent for down-level rendering.
    pub legacy_hancom_substitute: &'static str,
}

/// Comprehensive 25-entry Hancom & Korean typeface metric matrix.
pub const HANCOM_FONT_MATRIX: &[HancomFontMetricsEntry] = &[
    HancomFontMetricsEntry {
        canonical_name: "함초롬바탕",
        aliases: &[
            "HCR Batang",
            "함초롬바탕 확장",
            "함초롬바탕 확장B",
            "HYHCRBatang",
        ],
        category: FontCategory::SerifBatang,
        introduced_version: HancomEngineVersion::Hwp2010,
        units_per_em: 1000,
        ascent_permille: 880,
        descent_permille: 120,
        line_gap_permille: 150,
        x_height_permille: 520,
        cap_height_permille: 740,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 520,
        space_advance_permille: 300,
        open_source_substitute: "Noto Serif KR",
        legacy_hancom_substitute: "바탕",
    },
    HancomFontMetricsEntry {
        canonical_name: "함초롬돋움",
        aliases: &["HCR Dotum", "함초롬돋움 확장", "함초롬돋움 확장B"],
        category: FontCategory::SansDotum,
        introduced_version: HancomEngineVersion::Hwp2010,
        units_per_em: 1000,
        ascent_permille: 880,
        descent_permille: 120,
        line_gap_permille: 150,
        x_height_permille: 540,
        cap_height_permille: 750,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 540,
        space_advance_permille: 310,
        open_source_substitute: "Noto Sans KR",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "바탕",
        aliases: &["Batang", "바탕 보통"],
        category: FontCategory::SerifBatang,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 485,
        cap_height_permille: 710,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 500,
        space_advance_permille: 333,
        open_source_substitute: "Noto Serif KR",
        legacy_hancom_substitute: "신명조",
    },
    HancomFontMetricsEntry {
        canonical_name: "바탕체",
        aliases: &["BatangChe"],
        category: FontCategory::Monospace,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 485,
        cap_height_permille: 710,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 500,
        space_advance_permille: 500,
        open_source_substitute: "Noto Serif KR",
        legacy_hancom_substitute: "바탕",
    },
    HancomFontMetricsEntry {
        canonical_name: "돋움",
        aliases: &["Dotum", "돋움 보통"],
        category: FontCategory::SansDotum,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 515,
        cap_height_permille: 725,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 520,
        space_advance_permille: 333,
        open_source_substitute: "Noto Sans KR",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "돋움체",
        aliases: &["DotumChe"],
        category: FontCategory::Monospace,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 515,
        cap_height_permille: 725,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 500,
        space_advance_permille: 500,
        open_source_substitute: "D2Coding",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "굴림",
        aliases: &["Gulim", "굴림 보통"],
        category: FontCategory::RoundedGulim,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 510,
        cap_height_permille: 720,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 520,
        space_advance_permille: 333,
        open_source_substitute: "NanumGothic",
        legacy_hancom_substitute: "굴림",
    },
    HancomFontMetricsEntry {
        canonical_name: "굴림체",
        aliases: &["GulimChe"],
        category: FontCategory::Monospace,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 510,
        cap_height_permille: 720,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 500,
        space_advance_permille: 500,
        open_source_substitute: "D2Coding",
        legacy_hancom_substitute: "굴림",
    },
    HancomFontMetricsEntry {
        canonical_name: "궁서",
        aliases: &["Gungsuh", "궁서 보통"],
        category: FontCategory::CalligraphicGungsuh,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 475,
        cap_height_permille: 700,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 510,
        space_advance_permille: 333,
        open_source_substitute: "Gowun Batang",
        legacy_hancom_substitute: "궁서",
    },
    HancomFontMetricsEntry {
        canonical_name: "궁서체",
        aliases: &["GungsuhChe"],
        category: FontCategory::CalligraphicGungsuh,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1024,
        ascent_permille: 858,
        descent_permille: 142,
        line_gap_permille: 0,
        x_height_permille: 475,
        cap_height_permille: 700,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 500,
        space_advance_permille: 500,
        open_source_substitute: "Gowun Batang",
        legacy_hancom_substitute: "궁서",
    },
    HancomFontMetricsEntry {
        canonical_name: "맑은 고딕",
        aliases: &["Malgun Gothic", "맑은고딕", "MalgunGothic"],
        category: FontCategory::SansDotum,
        introduced_version: HancomEngineVersion::Hwp2010,
        units_per_em: 2048,
        ascent_permille: 895,
        descent_permille: 195,
        line_gap_permille: 140,
        x_height_permille: 545,
        cap_height_permille: 745,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 535,
        space_advance_permille: 295,
        open_source_substitute: "Noto Sans KR",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "신명조",
        aliases: &["SinMyeongJo", "한양신명조", "HYSinMyeongJo", "HY신명조"],
        category: FontCategory::SerifBatang,
        introduced_version: HancomEngineVersion::Hwp97,
        units_per_em: 1000,
        ascent_permille: 850,
        descent_permille: 150,
        line_gap_permille: 0,
        x_height_permille: 490,
        cap_height_permille: 715,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 500,
        space_advance_permille: 330,
        open_source_substitute: "Noto Serif KR",
        legacy_hancom_substitute: "바탕",
    },
    HancomFontMetricsEntry {
        canonical_name: "휴먼명조",
        aliases: &["HumanMyeongjo", "휴먼명조 보통", "Hancom HumanMyeongjo"],
        category: FontCategory::SerifBatang,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1000,
        ascent_permille: 860,
        descent_permille: 140,
        line_gap_permille: 20,
        x_height_permille: 495,
        cap_height_permille: 720,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 510,
        space_advance_permille: 330,
        open_source_substitute: "NanumMyeongjo",
        legacy_hancom_substitute: "바탕",
    },
    HancomFontMetricsEntry {
        canonical_name: "휴먼고딕",
        aliases: &["HumanGothic", "휴먼고딕 보통", "휴먼둥근헤드라인"],
        category: FontCategory::SansDotum,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1000,
        ascent_permille: 860,
        descent_permille: 140,
        line_gap_permille: 20,
        x_height_permille: 525,
        cap_height_permille: 735,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 530,
        space_advance_permille: 320,
        open_source_substitute: "NanumGothic",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "HY견고딕",
        aliases: &["HYGothic-Extra", "HY견고딕 보통"],
        category: FontCategory::Headline,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1000,
        ascent_permille: 865,
        descent_permille: 135,
        line_gap_permille: 30,
        x_height_permille: 550,
        cap_height_permille: 760,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 560,
        space_advance_permille: 340,
        open_source_substitute: "Noto Sans KR Bold",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "HY견명조",
        aliases: &["HYMyeongJo-Extra", "HY견명조 보통"],
        category: FontCategory::Headline,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1000,
        ascent_permille: 865,
        descent_permille: 135,
        line_gap_permille: 30,
        x_height_permille: 510,
        cap_height_permille: 730,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 535,
        space_advance_permille: 335,
        open_source_substitute: "Noto Serif KR Bold",
        legacy_hancom_substitute: "바탕",
    },
    HancomFontMetricsEntry {
        canonical_name: "HY중고딕",
        aliases: &["HYGothic-Medium", "HY중고딕 보통"],
        category: FontCategory::SansDotum,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1000,
        ascent_permille: 860,
        descent_permille: 140,
        line_gap_permille: 25,
        x_height_permille: 535,
        cap_height_permille: 745,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 540,
        space_advance_permille: 330,
        open_source_substitute: "Noto Sans KR",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "HY헤드라인M",
        aliases: &["HYHeadLine-Medium", "HY헤드라인"],
        category: FontCategory::Headline,
        introduced_version: HancomEngineVersion::Hwp2002,
        units_per_em: 1000,
        ascent_permille: 870,
        descent_permille: 130,
        line_gap_permille: 30,
        x_height_permille: 560,
        cap_height_permille: 770,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 565,
        space_advance_permille: 340,
        open_source_substitute: "Noto Sans KR Bold",
        legacy_hancom_substitute: "HY견고딕",
    },
    HancomFontMetricsEntry {
        canonical_name: "한컴바탕",
        aliases: &["HancomBatang", "Hancom Batang"],
        category: FontCategory::SerifBatang,
        introduced_version: HancomEngineVersion::Hwp2022,
        units_per_em: 1000,
        ascent_permille: 885,
        descent_permille: 115,
        line_gap_permille: 145,
        x_height_permille: 525,
        cap_height_permille: 745,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 525,
        space_advance_permille: 300,
        open_source_substitute: "Noto Serif KR",
        legacy_hancom_substitute: "함초롬바탕",
    },
    HancomFontMetricsEntry {
        canonical_name: "한컴돋움",
        aliases: &["HancomDotum", "Hancom Dotum"],
        category: FontCategory::SansDotum,
        introduced_version: HancomEngineVersion::Hwp2022,
        units_per_em: 1000,
        ascent_permille: 885,
        descent_permille: 115,
        line_gap_permille: 145,
        x_height_permille: 545,
        cap_height_permille: 755,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 540,
        space_advance_permille: 305,
        open_source_substitute: "Noto Sans KR",
        legacy_hancom_substitute: "함초롬돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "나눔명조",
        aliases: &["NanumMyeongjo", "Nanum Myeongjo"],
        category: FontCategory::SerifBatang,
        introduced_version: HancomEngineVersion::Hwp2010,
        units_per_em: 1000,
        ascent_permille: 880,
        descent_permille: 120,
        line_gap_permille: 150,
        x_height_permille: 510,
        cap_height_permille: 730,
        avg_cjk_advance_permille: 960,
        avg_latin_advance_permille: 515,
        space_advance_permille: 290,
        open_source_substitute: "NanumMyeongjo",
        legacy_hancom_substitute: "바탕",
    },
    HancomFontMetricsEntry {
        canonical_name: "나눔고딕",
        aliases: &["NanumGothic", "Nanum Gothic"],
        category: FontCategory::SansDotum,
        introduced_version: HancomEngineVersion::Hwp2010,
        units_per_em: 1000,
        ascent_permille: 880,
        descent_permille: 120,
        line_gap_permille: 150,
        x_height_permille: 540,
        cap_height_permille: 750,
        avg_cjk_advance_permille: 960,
        avg_latin_advance_permille: 535,
        space_advance_permille: 300,
        open_source_substitute: "NanumGothic",
        legacy_hancom_substitute: "돋움",
    },
    HancomFontMetricsEntry {
        canonical_name: "Times New Roman",
        aliases: &["Times", "Nimbus Roman", "Liberation Serif"],
        category: FontCategory::LatinSerif,
        introduced_version: HancomEngineVersion::Hwp97,
        units_per_em: 2048,
        ascent_permille: 891,
        descent_permille: 216,
        line_gap_permille: 42,
        x_height_permille: 448,
        cap_height_permille: 662,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 455,
        space_advance_permille: 250,
        open_source_substitute: "Liberation Serif",
        legacy_hancom_substitute: "Times New Roman",
    },
    HancomFontMetricsEntry {
        canonical_name: "Arial",
        aliases: &["Helvetica", "Liberation Sans", "Arimo"],
        category: FontCategory::LatinSans,
        introduced_version: HancomEngineVersion::Hwp97,
        units_per_em: 2048,
        ascent_permille: 905,
        descent_permille: 212,
        line_gap_permille: 33,
        x_height_permille: 519,
        cap_height_permille: 716,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 520,
        space_advance_permille: 278,
        open_source_substitute: "Liberation Sans",
        legacy_hancom_substitute: "Arial",
    },
    HancomFontMetricsEntry {
        canonical_name: "D2Coding",
        aliases: &[
            "Courier New",
            "Consolas",
            "DejaVu Sans Mono",
            "JetBrains Mono",
        ],
        category: FontCategory::Monospace,
        introduced_version: HancomEngineVersion::Hwp2014,
        units_per_em: 1000,
        ascent_permille: 860,
        descent_permille: 140,
        line_gap_permille: 100,
        x_height_permille: 530,
        cap_height_permille: 735,
        avg_cjk_advance_permille: 1000,
        avg_latin_advance_permille: 500,
        space_advance_permille: 500,
        open_source_substitute: "D2Coding",
        legacy_hancom_substitute: "돋움체",
    },
];

/// Synthetic (faux) bold widening & oblique shear factors for a Hancom engine version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SyntheticStyleFactors {
    /// Additional horizontal glyph advance widening in permille (`60` = +6.0%, `35` = +3.5%).
    pub bold_advance_widening_permille: i32,
    /// Outline stroke dilation in permille of em when synthesizing faux bold.
    pub bold_stroke_embolden_permille: i32,
    /// Oblique shear angle in millidegrees (`16_000` = 16.0°, `12_000` = 12.0°).
    pub oblique_shear_mdeg: i32,
    /// Tangent of the oblique shear angle multiplied by 1000 (`tan(16°) ≈ 287`, `tan(12°) ≈ 213`).
    pub oblique_tan_permille: i32,
    /// Horizontal right overhang at cap-height in permille of em (`cap_height * tan(angle)`).
    pub oblique_right_overhang_permille: i32,
}

/// Complete resolved font metric and substitution bundle at a target size & profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedFontCompat {
    pub requested_name: String,
    pub matched_canonical: String,
    pub substitute_name: String,
    pub category: FontCategory,
    pub exact_match: bool,
    pub metrics: FontVerticalMetricsHwp,
    pub cjk_advance_hwp: HwpUnit,
    pub latin_advance_hwp: HwpUnit,
    pub space_advance_hwp: HwpUnit,
    pub synthetic: SyntheticStyleFactors,
}

/// Single version-comparison finding inside a [`CompatReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatDiffItem {
    pub category: CompatCategory,
    pub severity: CompatSeverity,
    pub location: String,
    pub summary: String,
    pub version_a_value: String,
    pub version_b_value: String,
    pub delta_hwpunit: i32,
}

/// Comprehensive cross-version compatibility audit comparing two Hancom engine versions
/// on the same [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatReport {
    pub version_a: HancomEngineVersion,
    pub version_b: HancomEngineVersion,
    pub quirks_only_in_a: QuirkFlags,
    pub quirks_only_in_b: QuirkFlags,
    pub total_paragraphs_audited: usize,
    pub total_tables_audited: usize,
    pub total_fonts_audited: usize,
    /// Cumulative signed vertical height drift across all body paragraphs (`version_b - version_a`).
    pub estimated_vertical_drift_hwp: i32,
    pub max_single_line_delta_hwp: i32,
    pub max_tab_delta_hwp: i32,
    pub font_substitution_count: usize,
    pub items: Vec<CompatDiffItem>,
}

impl CompatReport {
    /// Returns `true` if any item in the report is classified as [`CompatSeverity::Breaking`].
    pub fn has_breaking_diffs(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item.severity, CompatSeverity::Breaking))
    }

    /// Count items matching a specific [`CompatSeverity`].
    pub fn count_by_severity(&self, severity: CompatSeverity) -> usize {
        self.items.iter().filter(|i| i.severity == severity).count()
    }

    /// Count items matching a specific [`CompatCategory`].
    pub fn count_by_category(&self, category: CompatCategory) -> usize {
        self.items.iter().filter(|i| i.category == category).count()
    }

    /// Produce a concise multi-line human-readable summary of the report.
    pub fn format_summary(&self) -> String {
        format!(
            "CompatReport ({} vs {}): {} diffs ({} breaking, {} warning, {} info); vertical_drift={} HWPUNIT ({:.2} pt), max_line_delta={} HWPUNIT, max_tab_delta={} HWPUNIT, font_subs={}",
            self.version_a,
            self.version_b,
            self.items.len(),
            self.count_by_severity(CompatSeverity::Breaking),
            self.count_by_severity(CompatSeverity::Warning),
            self.count_by_severity(CompatSeverity::Info),
            self.estimated_vertical_drift_hwp,
            HwpUnit::new(self.estimated_vertical_drift_hwp).to_pt(),
            self.max_single_line_delta_hwp,
            self.max_tab_delta_hwp,
            self.font_substitution_count,
        )
    }
}

/// Look up a Hancom / Korean / Latin font in [`HANCOM_FONT_MATRIX`] by exact canonical name,
/// alias, or case-insensitive normalized substring match.
pub fn lookup_hancom_font_metrics(face_name: &str) -> Option<&'static HancomFontMetricsEntry> {
    let trimmed = face_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = normalize_font_key(trimmed);

    // 1. Exact canonical or alias match (case/whitespace normalized)
    for entry in HANCOM_FONT_MATRIX {
        if normalize_font_key(entry.canonical_name) == normalized {
            return Some(entry);
        }
        for &alias in entry.aliases {
            if normalize_font_key(alias) == normalized {
                return Some(entry);
            }
        }
    }

    // 2. Prefix/contains match for variant names like "함초롬바탕 Bold" or "HY견고딕-Extra"
    for entry in HANCOM_FONT_MATRIX {
        let canon = normalize_font_key(entry.canonical_name);
        if normalized.starts_with(&canon) || normalized.contains(&canon) {
            return Some(entry);
        }
        for &alias in entry.aliases {
            let a = normalize_font_key(alias);
            if a.len() >= 4 && normalized.contains(&a) {
                return Some(entry);
            }
        }
    }

    None
}

/// Compute synthetic bold widening and oblique shear factors for a given version & style flags.
pub const fn synthetic_style_factors(
    version: HancomEngineVersion,
    quirks: QuirkFlags,
    bold: bool,
    italic: bool,
) -> SyntheticStyleFactors {
    let (bold_widening, bold_embolden) =
        if bold && quirks.contains(QuirkFlags::SYNTHETIC_BOLD_WIDENS_ADVANCE) {
            match version {
                HancomEngineVersion::Hwp97
                | HancomEngineVersion::Hwp2002
                | HancomEngineVersion::Hwp2005
                | HancomEngineVersion::Hwp2007 => (60, 42),
                HancomEngineVersion::Hwp2010 => (45, 34),
                HancomEngineVersion::HwpxKsX6101 => (25, 22),
                _ => (35, 28),
            }
        } else {
            (0, 0)
        };

    let (oblique_mdeg, oblique_tan, oblique_overhang) = if italic {
        if quirks.contains(QuirkFlags::SYNTHETIC_OBLIQUE_SHEAR_LEGACY) {
            // 16° shear: tan(16°) ≈ 0.2867 -> 287‰; cap-height ~720‰ * 0.287 ≈ 207‰
            (16_000, 287, 207)
        } else if matches!(version, HancomEngineVersion::HwpxKsX6101) {
            // KS X 6101 CSS/SVG standard skewX(atan(0.2) ≈ 11.31°): tan = 200‰
            (11_310, 200, 148)
        } else {
            // HWP 2010–2024 modern 12° shear: tan(12°) ≈ 0.2126 -> 213‰
            (12_000, 213, 158)
        }
    } else {
        (0, 0, 0)
    };

    SyntheticStyleFactors {
        bold_advance_widening_permille: bold_widening,
        bold_stroke_embolden_permille: bold_embolden,
        oblique_shear_mdeg: oblique_mdeg,
        oblique_tan_permille: oblique_tan,
        oblique_right_overhang_permille: oblique_overhang,
    }
}

/// Resolve complete font metrics, substitute stack, advance widths, and synthetic style factors
/// for a typeface at `base_size` under `profile`.
pub fn resolve_font_compat(
    face_name: &str,
    base_size: HwpUnit,
    bold: bool,
    italic: bool,
    use_font_space: bool,
    profile: &CompatProfile,
) -> ResolvedFontCompat {
    let quirks = profile.quirks;
    let em = base_size.raw().max(100);

    let (entry, exact_match) = match lookup_hancom_font_metrics(face_name) {
        Some(found) => (found, true),
        None => (fallback_entry_for_unknown(face_name, profile), false),
    };

    let substitute_name = if quirks.contains(QuirkFlags::LEGACY_GULIM_BATANG_SUBSTITUTION)
        && profile.engine_version.is_pre_hamchorom()
        && entry.introduced_version.release_year() > profile.engine_version.release_year()
    {
        entry.legacy_hancom_substitute.to_string()
    } else {
        entry.open_source_substitute.to_string()
    };

    let metrics = if quirks.contains(QuirkFlags::LEGACY_1EM_LINE_HEIGHT)
        && !quirks.contains(QuirkFlags::FONT_METRIC_LINE_HEIGHT)
    {
        // Legacy HWP 97–2007 clamps vertical em box without OS/2 lineGap
        FontVerticalMetricsHwp::from_permille(
            HwpUnit::new(em),
            entry.ascent_permille.clamp(800, 865),
            1000 - entry.ascent_permille.clamp(800, 865),
            0,
            entry.x_height_permille,
            entry.cap_height_permille,
        )
    } else {
        FontVerticalMetricsHwp::from_permille(
            HwpUnit::new(em),
            entry.ascent_permille,
            entry.descent_permille,
            entry.line_gap_permille,
            entry.x_height_permille,
            entry.cap_height_permille,
        )
    };

    let synthetic = synthetic_style_factors(profile.engine_version, quirks, bold, italic);
    let bold_factor = 1000i32.saturating_add(synthetic.bold_advance_widening_permille);

    let raw_cjk = scale_permille(
        scale_permille(em, entry.avg_cjk_advance_permille),
        bold_factor,
    );
    let raw_latin = scale_permille(
        scale_permille(em, entry.avg_latin_advance_permille),
        bold_factor,
    );
    let space_pm = if use_font_space || quirks.contains(QuirkFlags::USE_FONT_SPACE_BY_DEFAULT) {
        entry.space_advance_permille
    } else {
        500
    };
    let raw_space = scale_permille(em, space_pm);

    let round_hft = |v: i32| -> i32 {
        if quirks.contains(QuirkFlags::HFT_BITMAP_METRIC_ROUNDING) {
            round_div_i64(i64::from(v), 10).saturating_mul(10)
        } else {
            v
        }
    };

    ResolvedFontCompat {
        requested_name: face_name.to_string(),
        matched_canonical: entry.canonical_name.to_string(),
        substitute_name,
        category: entry.category,
        exact_match,
        metrics,
        cjk_advance_hwp: HwpUnit::new(round_hft(raw_cjk).max(1)),
        latin_advance_hwp: HwpUnit::new(round_hft(raw_latin).max(1)),
        space_advance_hwp: HwpUnit::new(round_hft(raw_space).max(1)),
        synthetic,
    }
}

/// Deterministically estimate the horizontal width in HWPUNIT of a text run under a [`CompatProfile`].
pub fn estimate_run_width_hwp(
    text: &str,
    char_shape: &CharShape,
    face_name: &str,
    profile: &CompatProfile,
) -> HwpUnit {
    if text.is_empty() {
        return HwpUnit::ZERO;
    }
    let resolved = resolve_font_compat(
        face_name,
        char_shape.base_size,
        char_shape.bold,
        char_shape.italic,
        char_shape.use_font_space,
        profile,
    );
    let quirks = profile.quirks;
    let mut total_width = 0i32;

    for ch in text.chars() {
        let script = ScriptGroup::classify_char(ch);
        let ratio = i32::from(char_shape.ratio_for_script(script).clamp(50, 200));
        let spacing = i32::from(char_shape.spacing_for_script(script).clamp(-50, 50));
        let rel_size = i32::from(char_shape.rel_size_for_script(script).clamp(10, 250));

        let base_adv = if ch == ' ' {
            resolved.space_advance_hwp.raw()
        } else if is_compressible_cjk_punctuation(ch)
            && quirks.contains(QuirkFlags::CJK_PROPORTIONAL_PUNCTUATION_COMPRESS)
        {
            scale_permille(resolved.cjk_advance_hwp.raw(), 750)
        } else {
            match script {
                ScriptGroup::Hangul | ScriptGroup::Hanja | ScriptGroup::Japanese => {
                    resolved.cjk_advance_hwp.raw()
                }
                ScriptGroup::Latin => resolved.latin_advance_hwp.raw(),
                ScriptGroup::Symbol | ScriptGroup::Other | ScriptGroup::User => {
                    if (ch as u32) >= 0x2000 {
                        resolved.cjk_advance_hwp.raw()
                    } else {
                        resolved.latin_advance_hwp.raw()
                    }
                }
            }
        };

        let sized = round_div_i64(i64::from(base_adv) * i64::from(rel_size), 100);
        let stretched = round_div_i64(i64::from(sized) * i64::from(ratio), 100);
        let tracking = round_div_i64(i64::from(sized) * i64::from(spacing), 100);
        let glyph_adv = stretched.saturating_add(tracking).max(1);
        total_width = total_width.saturating_add(glyph_adv);
    }

    // Add right-side oblique overhang on trailing italic glyph
    if char_shape.italic && resolved.synthetic.oblique_right_overhang_permille > 0 {
        let overhang = scale_permille(
            char_shape.base_size.raw(),
            resolved.synthetic.oblique_right_overhang_permille,
        );
        total_width = total_width.saturating_add(overhang);
    }

    HwpUnit::new(total_width)
}

/// Diff two [`HancomEngineVersion`] targets across a full [`Document`], producing a quantified
/// [`CompatReport`] with HWPUNIT vertical drift, tab/indent deltas, border precedence changes,
/// font substitution/metric diffs, and header/footer/footnote divergence items.
pub fn diff_document_versions(
    doc: &Document,
    version_a: HancomEngineVersion,
    version_b: HancomEngineVersion,
) -> CompatReport {
    let profile_a = CompatProfile::for_version(version_a);
    let profile_b = CompatProfile::for_version(version_b);
    let (quirks_only_in_a, quirks_only_in_b) = profile_a.diff_quirks(&profile_b);

    let mut items: Vec<CompatDiffItem> = Vec::new();
    let mut total_paragraphs_audited = 0usize;
    let mut total_tables_audited = 0usize;
    let total_fonts_audited = doc.doc_info.fonts.len();
    let mut estimated_vertical_drift_hwp = 0i32;
    let mut max_single_line_delta_hwp = 0i32;
    let mut max_tab_delta_hwp = 0i32;
    let mut font_substitution_count = 0usize;

    // 1. Font metrics & substitution audit
    let ref_size = HwpUnit::new(1000);
    for face in &doc.doc_info.fonts {
        let res_a = resolve_font_compat(&face.name, ref_size, false, false, false, &profile_a);
        let res_b = resolve_font_compat(&face.name, ref_size, false, false, false, &profile_b);

        if res_a.substitute_name != res_b.substitute_name || !res_a.exact_match {
            font_substitution_count += 1;
        }

        let box_a = res_a.metrics.full_line_box_height();
        let box_b = res_b.metrics.full_line_box_height();
        let delta = box_b.saturating_sub(box_a);
        if delta != 0 || res_a.substitute_name != res_b.substitute_name {
            let severity = if delta.abs() >= 150 {
                CompatSeverity::Warning
            } else {
                CompatSeverity::Info
            };
            items.push(CompatDiffItem {
                category: CompatCategory::FontMetrics,
                severity,
                location: format!("DocInfo.fonts[{}] '{}'", face.id, face.name),
                summary: format!(
                    "Font 10pt line-box / substitute differs between {} and {}",
                    version_a, version_b
                ),
                version_a_value: format!("{} HWPUNIT (sub: {})", box_a, res_a.substitute_name),
                version_b_value: format!("{} HWPUNIT (sub: {})", box_b, res_b.substitute_name),
                delta_hwpunit: delta,
            });
        }
    }

    // 2. Paragraph line-height, tab/indent, table, and furniture audit across sections
    let default_tab_def = doc.doc_info.tab_defs.first().cloned().unwrap_or_default();

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        let content_width = sec.page_def.content_width();

        // 2a. Header / Footer overlap check if section carries headers or footers
        if !sec.headers.is_empty() || !sec.footers.is_empty() {
            let est_header_h = if sec.headers.is_empty() {
                HwpUnit::ZERO
            } else {
                HwpUnit::new((sec.headers[0].paragraphs.len().max(1) as i32).saturating_mul(1600))
            };
            let est_footer_h = if sec.footers.is_empty() {
                HwpUnit::ZERO
            } else {
                HwpUnit::new((sec.footers[0].paragraphs.len().max(1) as i32).saturating_mul(1600))
            };
            let hf_a =
                solve_header_footer_overlap(&sec.page_def, est_header_h, est_footer_h, &profile_a);
            let hf_b =
                solve_header_footer_overlap(&sec.page_def, est_header_h, est_footer_h, &profile_b);
            let body_top_delta = hf_b
                .effective_body_top
                .raw()
                .saturating_sub(hf_a.effective_body_top.raw());
            if body_top_delta != 0 || hf_a.header_overlaps_body != hf_b.header_overlaps_body {
                items.push(CompatDiffItem {
                    category: CompatCategory::FloatAndFurniture,
                    severity: CompatSeverity::Warning,
                    location: format!("Section[{sec_idx}].HeaderFooter"),
                    summary: "Header/footer body-push vs overlap policy diverges".to_string(),
                    version_a_value: format!(
                        "body_top={} overlap={}",
                        hf_a.effective_body_top.raw(),
                        hf_a.header_overlaps_body
                    ),
                    version_b_value: format!(
                        "body_top={} overlap={}",
                        hf_b.effective_body_top.raw(),
                        hf_b.header_overlaps_body
                    ),
                    delta_hwpunit: body_top_delta,
                });
            }
        }

        // 2b. Per-paragraph metrics, tabs, tables, and footnotes
        let mut section_has_footnote = false;
        for (para_idx, para) in sec.paragraphs.iter().enumerate() {
            total_paragraphs_audited += 1;

            let sol_a =
                solve_paragraph_metrics_from_model(doc, para, &profile_a, HwpUnit::ZERO, false);
            let sol_b =
                solve_paragraph_metrics_from_model(doc, para, &profile_b, HwpUnit::ZERO, false);
            let line_delta = sol_b
                .line_height
                .raw()
                .saturating_sub(sol_a.line_height.raw());
            estimated_vertical_drift_hwp = estimated_vertical_drift_hwp.saturating_add(line_delta);
            if line_delta.abs() > max_single_line_delta_hwp.abs() {
                max_single_line_delta_hwp = line_delta;
            }
            if line_delta.abs() >= 25 {
                let severity = if line_delta.abs() >= 200 {
                    CompatSeverity::Breaking
                } else {
                    CompatSeverity::Warning
                };
                items.push(CompatDiffItem {
                    category: CompatCategory::LineMetrics,
                    severity,
                    location: format!("Section[{sec_idx}].Paragraph[{para_idx}]"),
                    summary: "Line height diverges across engine versions".to_string(),
                    version_a_value: format!("{} HWPUNIT", sol_a.line_height.raw()),
                    version_b_value: format!("{} HWPUNIT", sol_b.line_height.raw()),
                    delta_hwpunit: line_delta,
                });
            }

            // Tab & hanging-indent diff on paragraphs with indent or Tab controls
            let ps = doc.doc_info.para_shape(para.para_shape_id);
            let has_tab = para
                .runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::Tab)));
            if has_tab || ps.indent.raw() != 0 {
                let tab_def = doc
                    .doc_info
                    .tab_defs
                    .iter()
                    .find(|t| t.id == ps.tab_def_id)
                    .unwrap_or(&default_tab_def);
                let hang_a = resolve_hanging_indent(&ps, content_width, None, ref_size, &profile_a);
                let hang_b = resolve_hanging_indent(&ps, content_width, None, ref_size, &profile_b);
                let first_delta = hang_b
                    .first_line_x
                    .raw()
                    .saturating_sub(hang_a.first_line_x.raw());
                let tab_delta = if has_tab {
                    let probe_x = hang_a.first_line_x;
                    let t_a = resolve_next_tab_stop(
                        probe_x,
                        tab_def,
                        &hang_a,
                        profile_a.default_tab_interval,
                        &profile_a,
                    );
                    let t_b = resolve_next_tab_stop(
                        probe_x,
                        tab_def,
                        &hang_b,
                        profile_b.default_tab_interval,
                        &profile_b,
                    );
                    t_b.target_x.raw().saturating_sub(t_a.target_x.raw())
                } else {
                    0
                };
                let net_tab_delta = if tab_delta.abs() >= first_delta.abs() {
                    tab_delta
                } else {
                    first_delta
                };
                if net_tab_delta.abs() > max_tab_delta_hwp.abs() {
                    max_tab_delta_hwp = net_tab_delta;
                }
                if net_tab_delta != 0 {
                    items.push(CompatDiffItem {
                        category: CompatCategory::TabIndent,
                        severity: if net_tab_delta.abs() >= 400 {
                            CompatSeverity::Breaking
                        } else {
                            CompatSeverity::Warning
                        },
                        location: format!("Section[{sec_idx}].Paragraph[{para_idx}]"),
                        summary: "Tab target or hanging-indent anchor differs".to_string(),
                        version_a_value: format!("first_x={}", hang_a.first_line_x.raw()),
                        version_b_value: format!("first_x={}", hang_b.first_line_x.raw()),
                        delta_hwpunit: net_tab_delta,
                    });
                }
            }

            // Tables & Footnotes inside paragraph runs
            for run in &para.runs {
                if let Some(ctrl) = &run.control {
                    match ctrl {
                        InlineControl::Table(tbl) => {
                            total_tables_audited += 1;
                            audit_table_diff(
                                doc, tbl, sec_idx, para_idx, &profile_a, &profile_b, &mut items,
                            );
                        }
                        InlineControl::Footnote(_) => {
                            section_has_footnote = true;
                        }
                        _ => {}
                    }
                }
            }
        }

        if section_has_footnote {
            let fn_shape = FootnoteShape::default();
            let fn_a = solve_footnote_separator(&fn_shape, content_width, &profile_a);
            let fn_b = solve_footnote_separator(&fn_shape, content_width, &profile_b);
            let clearance_delta = fn_b
                .total_clearance_height
                .raw()
                .saturating_sub(fn_a.total_clearance_height.raw());
            if clearance_delta != 0 || fn_a.can_split_across_pages != fn_b.can_split_across_pages {
                items.push(CompatDiffItem {
                    category: CompatCategory::FloatAndFurniture,
                    severity: CompatSeverity::Info,
                    location: format!("Section[{sec_idx}].Footnotes"),
                    summary: "Footnote separator clearance or split policy differs".to_string(),
                    version_a_value: format!(
                        "clearance={} split={}",
                        fn_a.total_clearance_height.raw(),
                        fn_a.can_split_across_pages
                    ),
                    version_b_value: format!(
                        "clearance={} split={}",
                        fn_b.total_clearance_height.raw(),
                        fn_b.can_split_across_pages
                    ),
                    delta_hwpunit: clearance_delta,
                });
            }
        }
    }

    CompatReport {
        version_a,
        version_b,
        quirks_only_in_a,
        quirks_only_in_b,
        total_paragraphs_audited,
        total_tables_audited,
        total_fonts_audited,
        estimated_vertical_drift_hwp,
        max_single_line_delta_hwp,
        max_tab_delta_hwp,
        font_substitution_count,
        items,
    }
}

// ── Internal helpers ─────────────────────────────────────────────────────────

fn audit_table_diff(
    doc: &Document,
    tbl: &crate::model::Table,
    sec_idx: usize,
    para_idx: usize,
    profile_a: &CompatProfile,
    profile_b: &CompatProfile,
    items: &mut Vec<CompatDiffItem>,
) {
    let tbl_bf = doc.doc_info.border_fill(tbl.border_fill_id);
    let tbl_top = RichBorderEdge::from(tbl_bf.top);
    if let Some(first_cell) = tbl.cell(0, 0) {
        let cell_bf = doc.doc_info.border_fill(first_cell.border_fill_id);
        let cell_top = RichBorderEdge::from(cell_bf.top);
        let input = BorderResolveInput::perimeter_seam(BorderEdgeSide::Top, cell_top, tbl_top);
        let res_a = resolve_shared_cell_border(&input, profile_a);
        let res_b = resolve_shared_cell_border(&input, profile_b);
        if res_a.winner != res_b.winner
            || res_a.effective_paint_width != res_b.effective_paint_width
        {
            let delta = res_b
                .effective_paint_width
                .raw()
                .saturating_sub(res_a.effective_paint_width.raw());
            items.push(CompatDiffItem {
                category: CompatCategory::TableBorder,
                severity: CompatSeverity::Warning,
                location: format!("Section[{sec_idx}].Paragraph[{para_idx}].Table[{}]", tbl.id),
                summary: "Table perimeter border collapse winner differs".to_string(),
                version_a_value: format!(
                    "{:?} ({} HWPUNIT)",
                    res_a.winner,
                    res_a.effective_paint_width.raw()
                ),
                version_b_value: format!(
                    "{:?} ({} HWPUNIT)",
                    res_b.winner,
                    res_b.effective_paint_width.raw()
                ),
                delta_hwpunit: delta,
            });
        }
    }

    // Nested tables inside cells
    for row in &tbl.rows {
        for cell in &row.cells {
            for nested in cell.nested_tables() {
                let clamp_a =
                    clamp_nested_table_margins(cell.width, cell.margin, nested, profile_a);
                let clamp_b =
                    clamp_nested_table_margins(cell.width, cell.margin, nested, profile_b);
                let width_delta = clamp_b
                    .effective_inner_width
                    .raw()
                    .saturating_sub(clamp_a.effective_inner_width.raw());
                if width_delta != 0 || clamp_a.overflow_delta != clamp_b.overflow_delta {
                    items.push(CompatDiffItem {
                        category: CompatCategory::TableBorder,
                        severity: CompatSeverity::Breaking,
                        location: format!(
                            "Section[{sec_idx}].Paragraph[{para_idx}].Table[{}].Cell({},{})",
                            tbl.id, cell.row, cell.col
                        ),
                        summary: "Nested table-in-cell margin clamping differs".to_string(),
                        version_a_value: format!(
                            "width={} overflow={}",
                            clamp_a.effective_inner_width.raw(),
                            clamp_a.overflow_delta.raw()
                        ),
                        version_b_value: format!(
                            "width={} overflow={}",
                            clamp_b.effective_inner_width.raw(),
                            clamp_b.overflow_delta.raw()
                        ),
                        delta_hwpunit: width_delta,
                    });
                }
            }
        }
    }
}

fn normalize_font_key(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

fn fallback_entry_for_unknown(
    face_name: &str,
    profile: &CompatProfile,
) -> &'static HancomFontMetricsEntry {
    let lower = face_name.to_lowercase();
    if lower.contains("고딕")
        || lower.contains("돋움")
        || lower.contains("gothic")
        || lower.contains("dotum")
        || lower.contains("sans")
    {
        &HANCOM_FONT_MATRIX[1] // 함초롬돋움
    } else if lower.contains("굴림") || lower.contains("gulim") {
        &HANCOM_FONT_MATRIX[6] // 굴림
    } else if lower.contains("궁서") || lower.contains("gungsuh") {
        &HANCOM_FONT_MATRIX[8] // 궁서
    } else if lower.contains("mono") || lower.contains("code") || lower.contains("체") {
        &HANCOM_FONT_MATRIX[24] // D2Coding
    } else if profile.has_quirk(QuirkFlags::HAMCHOROM_METRIC_PROFILE) {
        &HANCOM_FONT_MATRIX[0] // 함초롬바탕
    } else {
        &HANCOM_FONT_MATRIX[2] // 바탕
    }
}

const fn is_compressible_cjk_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '「' | '」'
            | '『'
            | '』'
            | '《'
            | '》'
            | '〈'
            | '〉'
            | '【'
            | '】'
            | '（'
            | '）'
            | '〔'
            | '〕'
            | '，'
            | '。'
            | '、'
    )
}
