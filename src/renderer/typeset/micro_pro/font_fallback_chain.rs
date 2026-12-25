//! Multi-Script Font Fallback & Metric-Matched Optical `size-adjust` Cascade Resolver.
//!
//! Maps every Unicode script/block (`Hangul`, `Hanja`, `Kana`, `Latin`, `Greek`,
//! `Cyrillic`, `Arabic`, `Hebrew`, `Devanagari`, `Thai`, `MathSymbols`, `BoxDrawing`,
//! `Emoji`, plus CJK/Common punctuation and PUA) through:
//!
//! 1. **Hancom's 7-Language [`FontRef`]** (`hangul`, `latin`, `hanja`, `japanese`,
//!    `other`, `symbol`, `user`), mirroring `CharShape::font_ids[0..7]` and OWPML
//!    `<hh:fontRef>` / `<hh:relSz>` / `<hh:ratio>` / `<hh:spacing>` / `<hh:offset>`.
//! 2. **Style-Preserving OS Fallback Stacks** (`Windows`, `MacOs`, `Linux`,
//!    `WasmPortable`, `HancomNative`) matching Serif/Sans/Monospace/Math/Emoji lineage.
//! 3. **Metric-Matched Optical `size-adjust` Normalizer**: aligns x-height, cap-height,
//!    ideographic em-box height, and mathematical operator axis across mixed Korean +
//!    English + Math + International runs without requiring system font files on disk
//!    (100% pure-Rust, zero `unsafe`, zero `std::time`, `wasm32`-safe).

use crate::model::{CharShape, DocInfo, ScriptGroup};
use crate::renderer::font_env::OpenTypeFontMetrics;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ============================================================================
// Unicode Script & Block Classifier
// ============================================================================

/// Fine-grained Unicode script & symbol block classification driving font fallback
/// cascade selection and optical metric matching.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum UnicodeScriptBlock {
    /// Korean Hangul Syllables, Conjoining Jamo, Compat Jamo, Extended Jamo A/B.
    #[default]
    Hangul = 0,
    /// CJK Unified Ideographs (Basic + Ext A–I), Compatibility Ideographs, Radicals.
    Hanja = 1,
    /// Japanese Hiragana, Katakana, Small Kana, Katakana Phonetic Extensions.
    Kana = 2,
    /// Basic Latin, Latin-1 Supplement, Latin Extended A–G, Latin Extended Additional, IPA.
    Latin = 3,
    /// Greek & Coptic, Greek Extended.
    Greek = 4,
    /// Cyrillic, Cyrillic Supplement, Extended A–D.
    Cyrillic = 5,
    /// Arabic, Arabic Supplement, Extended A–C, Presentation Forms A/B.
    Arabic = 6,
    /// Hebrew, Hebrew Presentation Forms.
    Hebrew = 7,
    /// Devanagari, Devanagari Extended, Vedic Extensions.
    Devanagari = 8,
    /// Thai (`U+0E00..=U+0E7F`).
    Thai = 9,
    /// Mathematical Operators, Misc Math Symbols A/B, Supplemental Math Ops,
    /// Mathematical Alphanumeric Symbols, Arrows, Letterlike Symbols.
    MathSymbols = 10,
    /// Box Drawing (`U+2500..=U+257F`), Block Elements (`U+2580..=U+259F`), Geometric Shapes.
    BoxDrawing = 11,
    /// Emoji, Emoticons, Pictographs, Transport/Map, Dingbats, Regional Indicators.
    Emoji = 12,
    /// East Asian CJK Symbols & Punctuation (`「」『』。、，．（）【】`).
    CjkPunctuation = 13,
    /// Common ASCII/Unicode punctuation, whitespace, and control characters.
    CommonPunctuation = 14,
    /// Private Use Area (Hancom Old Hangul PUA `U+E000..=U+F8FF`, Supplementary PUA).
    PrivateUse = 15,
    /// Unclassified / other Unicode scripts.
    Unknown = 16,
}

impl UnicodeScriptBlock {
    /// Total number of script block variants.
    pub const COUNT: usize = 17;

    /// Canonical ordered list of all 13 primary script/symbol blocks plus auxiliary buckets.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Hangul,
        Self::Hanja,
        Self::Kana,
        Self::Latin,
        Self::Greek,
        Self::Cyrillic,
        Self::Arabic,
        Self::Hebrew,
        Self::Devanagari,
        Self::Thai,
        Self::MathSymbols,
        Self::BoxDrawing,
        Self::Emoji,
        Self::CjkPunctuation,
        Self::CommonPunctuation,
        Self::PrivateUse,
        Self::Unknown,
    ];

    /// Route this [`UnicodeScriptBlock`] into Hancom's canonical 7-language [`ScriptGroup`].
    #[inline]
    pub const fn to_hancom_script_group(self) -> ScriptGroup {
        match self {
            Self::Hangul | Self::CjkPunctuation => ScriptGroup::Hangul,
            Self::Latin | Self::CommonPunctuation => ScriptGroup::Latin,
            Self::Hanja => ScriptGroup::Hanja,
            Self::Kana => ScriptGroup::Japanese,
            Self::Greek
            | Self::Cyrillic
            | Self::Arabic
            | Self::Hebrew
            | Self::Devanagari
            | Self::Thai
            | Self::Unknown => ScriptGroup::Other,
            Self::MathSymbols | Self::BoxDrawing | Self::Emoji => ScriptGroup::Symbol,
            Self::PrivateUse => ScriptGroup::User,
        }
    }

    /// Returns `true` if this block is an East Asian square-em script (`Hangul`, `Hanja`, `Kana`).
    #[inline]
    pub const fn is_cjk_em_box(self) -> bool {
        matches!(
            self,
            Self::Hangul | Self::Hanja | Self::Kana | Self::CjkPunctuation
        )
    }

    /// Returns `true` if this block is a right-to-left script (`Arabic`, `Hebrew`).
    #[inline]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Arabic | Self::Hebrew)
    }

    /// Human-readable canonical script tag.
    #[inline]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Hangul => "Hang",
            Self::Hanja => "Hani",
            Self::Kana => "Kana",
            Self::Latin => "Latn",
            Self::Greek => "Grek",
            Self::Cyrillic => "Cyrl",
            Self::Arabic => "Arab",
            Self::Hebrew => "Hebr",
            Self::Devanagari => "Deva",
            Self::Thai => "Thai",
            Self::MathSymbols => "Zmth",
            Self::BoxDrawing => "Zbox",
            Self::Emoji => "Zsye",
            Self::CjkPunctuation => "Zcjkp",
            Self::CommonPunctuation => "Zyyy",
            Self::PrivateUse => "Qaaa",
            Self::Unknown => "Zzzz",
        }
    }
}

/// Classify any Unicode scalar value into its exact [`UnicodeScriptBlock`].
pub fn classify_unicode_script_block(ch: char) -> UnicodeScriptBlock {
    let cp = ch as u32;

    // 1. Korean Hangul (Syllables, Jamo, Compat Jamo, Extended Jamo A/B, Halfwidth Hangul)
    if matches!(
        cp,
        0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
            | 0xFFA0..=0xFFDC
    ) {
        return UnicodeScriptBlock::Hangul;
    }

    // 2. Japanese Kana (Hiragana, Katakana, Katakana Phonetic Ext, Kana Ext A/B, Halfwidth Katakana)
    if matches!(
        cp,
        0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0x31F0..=0x31FF
            | 0xFF66..=0xFF9F
            | 0x1AFF0..=0x1B16F
    ) {
        return UnicodeScriptBlock::Kana;
    }

    // 3. Hanja / CJK Unified Ideographs (Basic + Ext A–I, Compat Ideographs, Radicals, Strokes)
    if matches!(
        cp,
        0x2E80..=0x2FDF
            | 0x31C0..=0x31EF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x323AF
    ) {
        return UnicodeScriptBlock::Hanja;
    }

    // 4. CJK Punctuation & Fullwidth Forms (excluding fullwidth ASCII alnum)
    if matches!(
        cp,
        0x3000..=0x303F | 0xFE30..=0xFE4F | 0xFF01..=0xFF0F | 0xFF1A..=0xFF20 | 0xFF3B..=0xFF40 | 0xFF5B..=0xFF65
    ) {
        return UnicodeScriptBlock::CjkPunctuation;
    }

    // 5. Box Drawing, Block Elements & Geometric Shapes
    if matches!(cp, 0x2500..=0x25FF) {
        return UnicodeScriptBlock::BoxDrawing;
    }

    // 6. Emoji & Pictographs (check before Misc Symbols where emoji blocks sit)
    if matches!(
        cp,
        0x231A..=0x231B
            | 0x23E9..=0x23FA
            | 0x2600..=0x26FF
            | 0x2700..=0x27BF
            | 0x1F000..=0x1F0FF
            | 0x1F1E0..=0x1F1FF
            | 0x1F300..=0x1F5FF
            | 0x1F600..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F700..=0x1F77F
            | 0x1F900..=0x1F9FF
            | 0x1FA70..=0x1FAFF
    ) {
        return UnicodeScriptBlock::Emoji;
    }

    // 7. Mathematical Symbols, Operators, Arrows, Letterlike & Math Alphanumeric
    if matches!(
        cp,
        0x00B1
            | 0x00D7
            | 0x00F7
            | 0x2070..=0x209F
            | 0x2100..=0x214F
            | 0x2150..=0x218F
            | 0x2190..=0x21FF
            | 0x2200..=0x22FF
            | 0x2300..=0x2319
            | 0x231C..=0x23E8
            | 0x27C0..=0x27EF
            | 0x27F0..=0x27FF
            | 0x2900..=0x297F
            | 0x2980..=0x29FF
            | 0x2A00..=0x2AFF
            | 0x1D400..=0x1D7FF
    ) {
        return UnicodeScriptBlock::MathSymbols;
    }

    // 8. Greek & Coptic + Greek Extended
    if matches!(cp, 0x0370..=0x03FF | 0x1F00..=0x1FFF) {
        return UnicodeScriptBlock::Greek;
    }

    // 9. Cyrillic + Supplement + Extensions A–D
    if matches!(
        cp,
        0x0400..=0x04FF | 0x0500..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F | 0x1C80..=0x1C8F
    ) {
        return UnicodeScriptBlock::Cyrillic;
    }

    // 10. Hebrew + Hebrew Presentation Forms
    if matches!(cp, 0x0590..=0x05FF | 0xFB1D..=0xFB4F) {
        return UnicodeScriptBlock::Hebrew;
    }

    // 11. Arabic + Supplement + Extended A–C + Presentation Forms A/B
    if matches!(
        cp,
        0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x0870..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
    ) {
        return UnicodeScriptBlock::Arabic;
    }

    // 12. Devanagari + Extended + Vedic Extensions
    if matches!(cp, 0x0900..=0x097F | 0x1CD0..=0x1CFF | 0xA8E0..=0xA8FF) {
        return UnicodeScriptBlock::Devanagari;
    }

    // 13. Thai
    if matches!(cp, 0x0E00..=0x0E7F) {
        return UnicodeScriptBlock::Thai;
    }

    // 14. Private Use Area (Hancom Old Hangul PUA etc.)
    if matches!(cp, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD) {
        return UnicodeScriptBlock::PrivateUse;
    }

    // 15. Latin (Basic ASCII alnum, Latin-1 letters, Latin Extended A–G, IPA, Fullwidth Latin/Digits)
    if ch.is_ascii_alphanumeric()
        || matches!(
            cp,
            0x00C0..=0x00D6
                | 0x00D8..=0x00F6
                | 0x00F8..=0x024F
                | 0x0250..=0x02AF
                | 0x1D00..=0x1DBF
                | 0x1E00..=0x1EFF
                | 0x2C60..=0x2C7F
                | 0xA720..=0xA7FF
                | 0xAB30..=0xAB6F
                | 0xFF10..=0xFF19
                | 0xFF21..=0xFF3A
                | 0xFF41..=0xFF5A
        )
    {
        return UnicodeScriptBlock::Latin;
    }

    // 16. Common whitespace & ASCII/General Punctuation
    if ch.is_whitespace()
        || ch.is_ascii_punctuation()
        || ch.is_control()
        || matches!(cp, 0x00A0..=0x00BF | 0x2000..=0x206F)
    {
        return UnicodeScriptBlock::CommonPunctuation;
    }

    UnicodeScriptBlock::Unknown
}

// ============================================================================
// Hancom 7-Language FontRef Structure
// ============================================================================

/// Single slot descriptor inside Hancom's 7-language [`FontRef`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontSlotSpec {
    /// Font face index into `DocInfo.fonts` (per script bucket).
    pub font_id: u16,
    /// Primary font family name (e.g. `"함초롬바탕"`, `"Times New Roman"`).
    pub font_name: String,
    /// Per-script relative size percentage (`10..=250`, default `100`).
    pub rel_size_percent: u8,
    /// Per-script horizontal `char_ratio` percentage (`50..=200`, default `100`).
    pub ratio_percent: u8,
    /// Per-script character spacing percentage (`-50..=50`, default `0`).
    pub spacing_percent: i8,
    /// Per-script baseline offset percentage (`-100..=100`, default `0`).
    pub char_offset_percent: i8,
}

impl FontSlotSpec {
    /// Construct a standard 100% scale slot for `(font_id, font_name)`.
    pub fn new(font_id: u16, font_name: impl Into<String>) -> Self {
        Self {
            font_id,
            font_name: font_name.into(),
            rel_size_percent: 100,
            ratio_percent: 100,
            spacing_percent: 0,
            char_offset_percent: 0,
        }
    }
}

/// Complete Hancom 7-language `FontRef` (`hangul` / `latin` / `hanja` / `japanese` /
/// `other` / `symbol` / `user`), mirroring OWPML `<hh:fontRef>` and HWP 5.0 `CharShape`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontRef {
    pub hangul: FontSlotSpec,
    pub latin: FontSlotSpec,
    pub hanja: FontSlotSpec,
    pub japanese: FontSlotSpec,
    pub other: FontSlotSpec,
    pub symbol: FontSlotSpec,
    pub user: FontSlotSpec,
}

impl Default for FontRef {
    fn default() -> Self {
        Self::hancom_batang_serif()
    }
}

impl FontRef {
    /// Canonical Hancom serif document preset (`함초롬바탕` + `Times New Roman` + `Cambria Math`).
    pub fn hancom_batang_serif() -> Self {
        Self {
            hangul: FontSlotSpec::new(0, "함초롬바탕"),
            latin: FontSlotSpec::new(1, "Times New Roman"),
            hanja: FontSlotSpec::new(2, "함초롬바탕"),
            japanese: FontSlotSpec::new(3, "Noto Serif CJK JP"),
            other: FontSlotSpec::new(4, "Noto Serif"),
            symbol: FontSlotSpec::new(5, "Cambria Math"),
            user: FontSlotSpec::new(6, "함초롬바탕"),
        }
    }

    /// Canonical Hancom sans-serif document preset (`함초롬돋움` / `맑은 고딕` + `Arial`).
    pub fn hancom_dotum_sans() -> Self {
        Self {
            hangul: FontSlotSpec::new(0, "함초롬돋움"),
            latin: FontSlotSpec::new(1, "Arial"),
            hanja: FontSlotSpec::new(2, "함초롬돋움"),
            japanese: FontSlotSpec::new(3, "Noto Sans CJK JP"),
            other: FontSlotSpec::new(4, "Noto Sans"),
            symbol: FontSlotSpec::new(5, "Noto Sans Math"),
            user: FontSlotSpec::new(6, "함초롬돋움"),
        }
    }

    /// Modern Korean UI/document preset (`맑은 고딕` + `Calibri` + `STIX Two Math`).
    pub fn hancom_malgun_modern() -> Self {
        Self {
            hangul: FontSlotSpec::new(0, "맑은 고딕"),
            latin: FontSlotSpec::new(1, "Calibri"),
            hanja: FontSlotSpec::new(2, "맑은 고딕"),
            japanese: FontSlotSpec::new(3, "Yu Gothic"),
            other: FontSlotSpec::new(4, "Segoe UI"),
            symbol: FontSlotSpec::new(5, "STIX Two Math"),
            user: FontSlotSpec::new(6, "맑은 고딕"),
        }
    }

    /// Build a [`FontRef`] directly from a Hancom IR [`CharShape`] and optional [`DocInfo`].
    pub fn from_char_shape(cs: &CharShape, doc_info: Option<&DocInfo>) -> Self {
        let resolve_slot = |sg: ScriptGroup, default_name: &str| -> FontSlotSpec {
            let idx = sg.index();
            let fid = cs.font_ids[idx];
            let name = doc_info
                .and_then(|di| {
                    di.fonts
                        .iter()
                        .find(|f| f.id == fid && f.script == sg)
                        .or_else(|| di.fonts.iter().find(|f| f.id == fid))
                        .or_else(|| di.fonts.get(fid as usize))
                        .map(|f| f.name.clone())
                })
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| default_name.to_string());

            FontSlotSpec {
                font_id: fid,
                font_name: name,
                rel_size_percent: cs.rel_sizes[idx].clamp(10, 250),
                ratio_percent: cs.ratios[idx].clamp(50, 200),
                spacing_percent: cs.spacings[idx].clamp(-50, 50),
                char_offset_percent: cs.char_offsets[idx],
            }
        };

        Self {
            hangul: resolve_slot(ScriptGroup::Hangul, "함초롬바탕"),
            latin: resolve_slot(ScriptGroup::Latin, "Times New Roman"),
            hanja: resolve_slot(ScriptGroup::Hanja, "함초롬바탕"),
            japanese: resolve_slot(ScriptGroup::Japanese, "Noto Serif CJK JP"),
            other: resolve_slot(ScriptGroup::Other, "Noto Serif"),
            symbol: resolve_slot(ScriptGroup::Symbol, "Cambria Math"),
            user: resolve_slot(ScriptGroup::User, "함초롬바탕"),
        }
    }

    /// Borrow the [`FontSlotSpec`] corresponding to a Hancom [`ScriptGroup`].
    #[inline]
    pub fn slot(&self, script: ScriptGroup) -> &FontSlotSpec {
        match script {
            ScriptGroup::Hangul => &self.hangul,
            ScriptGroup::Latin => &self.latin,
            ScriptGroup::Hanja => &self.hanja,
            ScriptGroup::Japanese => &self.japanese,
            ScriptGroup::Other => &self.other,
            ScriptGroup::Symbol => &self.symbol,
            ScriptGroup::User => &self.user,
        }
    }

    /// Mutably borrow the [`FontSlotSpec`] corresponding to a Hancom [`ScriptGroup`].
    #[inline]
    pub fn slot_mut(&mut self, script: ScriptGroup) -> &mut FontSlotSpec {
        match script {
            ScriptGroup::Hangul => &mut self.hangul,
            ScriptGroup::Latin => &mut self.latin,
            ScriptGroup::Hanja => &mut self.hanja,
            ScriptGroup::Japanese => &mut self.japanese,
            ScriptGroup::Other => &mut self.other,
            ScriptGroup::Symbol => &mut self.symbol,
            ScriptGroup::User => &mut self.user,
        }
    }
}

// ============================================================================
// Font Style Class, OS Platform Stacks & Metric Catalog
// ============================================================================

/// Broad typographic style lineage preserved across fallback hops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FontStyleClass {
    #[default]
    Serif,
    Sans,
    Monospace,
    Math,
    Emoji,
}

/// Target operating system / runtime fallback profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OsPlatformProfile {
    /// Windows (Malgun Gothic, Batang, Times New Roman, Segoe UI, Cambria Math, Segoe UI Emoji).
    Windows,
    /// macOS / iOS (Apple SD Gothic Neo, AppleMyungjo, Helvetica Neue, Times, STIX Two Math, Apple Color Emoji).
    MacOs,
    /// Linux / Cloud / Server (Noto Serif/Sans CJK KR, Liberation Serif/Sans, STIX Two Math, Noto Color Emoji).
    #[default]
    Linux,
    /// Portable WebAssembly / Cross-platform Noto + STIX stack.
    WasmPortable,
    /// Hancom Native (`함초롬바탕`/`함초롬돋움` primary with OS fallbacks).
    HancomNative,
}

/// Exact normalized vertical & optical metrics for a known font family (all ratios per `1.0 em`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FontMetricProfile {
    /// Canonical family name.
    pub family: &'static str,
    /// Style lineage (`Serif`, `Sans`, `Monospace`, `Math`, `Emoji`).
    pub style_class: FontStyleClass,
    /// Design units per em (`1000` for CFF/OTF, `2048` for TrueType).
    pub units_per_em: u16,
    /// Typographic ascender ratio (`sTypoAscender / upem`).
    pub ascender_ratio: f64,
    /// Typographic descender ratio (`sTypoDescender / upem`, negative).
    pub descender_ratio: f64,
    /// Lowercase x-height ratio (`sxHeight / upem`).
    pub x_height_ratio: f64,
    /// Uppercase cap-height ratio (`sCapHeight / upem`).
    pub cap_height_ratio: f64,
    /// Effective ideographic em-box optical height ratio (`0.84`–`0.96`).
    pub ideographic_em_ratio: f64,
    /// Vertical math axis height above baseline as ratio of em (`~0.25`–`0.30`).
    pub math_axis_ratio: f64,
    /// Average horizontal advance width ratio.
    pub avg_advance_ratio: f64,
}

impl FontMetricProfile {
    /// Convert into the renderer's [`OpenTypeFontMetrics`].
    pub fn to_opentype_metrics(self) -> OpenTypeFontMetrics {
        let upem = f64::from(self.units_per_em.max(1));
        OpenTypeFontMetrics {
            ascender: (self.ascender_ratio * upem).round() as i16,
            descender: (self.descender_ratio * upem).round() as i16,
            line_gap: 0,
            units_per_em: self.units_per_em.max(1),
            ascender_ratio: self.ascender_ratio,
            descender_ratio: self.descender_ratio,
            line_gap_ratio: 0.0,
        }
    }

    /// Optical center of the glyph height above baseline (`cap_height * 0.5`).
    #[inline]
    pub fn optical_midline_ratio(self) -> f64 {
        self.cap_height_ratio * 0.5
    }
}

/// Built-in publication font metric catalog covering Korean, CJK, Latin, Greek/Cyrillic,
/// Arabic, Hebrew, Devanagari, Thai, Math, BoxDrawing, and Emoji families.
pub static FONT_METRIC_CATALOG: &[FontMetricProfile] = &[
    // --- Korean Serif & Sans (Hancom / Windows / macOS / Linux) ---
    FontMetricProfile {
        family: "함초롬바탕",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.520,
        cap_height_ratio: 0.740,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.340,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "함초롬돋움",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.540,
        cap_height_ratio: 0.750,
        ideographic_em_ratio: 0.890,
        math_axis_ratio: 0.345,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "바탕",
        style_class: FontStyleClass::Serif,
        units_per_em: 1024,
        ascender_ratio: 0.858,
        descender_ratio: -0.142,
        x_height_ratio: 0.500,
        cap_height_ratio: 0.730,
        ideographic_em_ratio: 0.870,
        math_axis_ratio: 0.335,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "돋움",
        style_class: FontStyleClass::Sans,
        units_per_em: 1024,
        ascender_ratio: 0.858,
        descender_ratio: -0.142,
        x_height_ratio: 0.535,
        cap_height_ratio: 0.745,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.340,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "굴림",
        style_class: FontStyleClass::Sans,
        units_per_em: 1024,
        ascender_ratio: 0.858,
        descender_ratio: -0.142,
        x_height_ratio: 0.530,
        cap_height_ratio: 0.740,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.340,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "맑은 고딕",
        style_class: FontStyleClass::Sans,
        units_per_em: 2048,
        ascender_ratio: 0.900,
        descender_ratio: -0.220,
        x_height_ratio: 0.545,
        cap_height_ratio: 0.755,
        ideographic_em_ratio: 0.895,
        math_axis_ratio: 0.350,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "나눔명조",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.515,
        cap_height_ratio: 0.735,
        ideographic_em_ratio: 0.875,
        math_axis_ratio: 0.335,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "나눔고딕",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.538,
        cap_height_ratio: 0.748,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.345,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Noto Serif CJK KR",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.518,
        cap_height_ratio: 0.733,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.340,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Noto Sans CJK KR",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.543,
        cap_height_ratio: 0.733,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.345,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "AppleMyungjo",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.505,
        cap_height_ratio: 0.725,
        ideographic_em_ratio: 0.875,
        math_axis_ratio: 0.335,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Apple SD Gothic Neo",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.540,
        cap_height_ratio: 0.745,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.345,
        avg_advance_ratio: 1.000,
    },
    // --- Japanese & CJK Hanja ---
    FontMetricProfile {
        family: "Noto Serif CJK JP",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.518,
        cap_height_ratio: 0.733,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.340,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Noto Sans CJK JP",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.543,
        cap_height_ratio: 0.733,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.345,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Yu Mincho",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.490,
        cap_height_ratio: 0.720,
        ideographic_em_ratio: 0.870,
        math_axis_ratio: 0.330,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Yu Gothic",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.530,
        cap_height_ratio: 0.740,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.340,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Hiragino Mincho ProN",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.510,
        cap_height_ratio: 0.730,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.335,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Hiragino Sans",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.880,
        descender_ratio: -0.120,
        x_height_ratio: 0.540,
        cap_height_ratio: 0.745,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.345,
        avg_advance_ratio: 1.000,
    },
    // --- Latin Serif, Sans & Monospace ---
    FontMetricProfile {
        family: "Times New Roman",
        style_class: FontStyleClass::Serif,
        units_per_em: 2048,
        ascender_ratio: 0.891,
        descender_ratio: -0.216,
        x_height_ratio: 0.448,
        cap_height_ratio: 0.662,
        ideographic_em_ratio: 0.850,
        math_axis_ratio: 0.250,
        avg_advance_ratio: 0.450,
    },
    FontMetricProfile {
        family: "Georgia",
        style_class: FontStyleClass::Serif,
        units_per_em: 2048,
        ascender_ratio: 0.917,
        descender_ratio: -0.219,
        x_height_ratio: 0.481,
        cap_height_ratio: 0.693,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.265,
        avg_advance_ratio: 0.510,
    },
    FontMetricProfile {
        family: "Liberation Serif",
        style_class: FontStyleClass::Serif,
        units_per_em: 2048,
        ascender_ratio: 0.891,
        descender_ratio: -0.216,
        x_height_ratio: 0.450,
        cap_height_ratio: 0.662,
        ideographic_em_ratio: 0.850,
        math_axis_ratio: 0.250,
        avg_advance_ratio: 0.455,
    },
    FontMetricProfile {
        family: "Noto Serif",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.920,
        descender_ratio: -0.240,
        x_height_ratio: 0.536,
        cap_height_ratio: 0.714,
        ideographic_em_ratio: 0.890,
        math_axis_ratio: 0.275,
        avg_advance_ratio: 0.520,
    },
    FontMetricProfile {
        family: "Arial",
        style_class: FontStyleClass::Sans,
        units_per_em: 2048,
        ascender_ratio: 0.905,
        descender_ratio: -0.212,
        x_height_ratio: 0.519,
        cap_height_ratio: 0.716,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.275,
        avg_advance_ratio: 0.520,
    },
    FontMetricProfile {
        family: "Calibri",
        style_class: FontStyleClass::Sans,
        units_per_em: 2048,
        ascender_ratio: 0.750,
        descender_ratio: -0.250,
        x_height_ratio: 0.467,
        cap_height_ratio: 0.632,
        ideographic_em_ratio: 0.830,
        math_axis_ratio: 0.255,
        avg_advance_ratio: 0.470,
    },
    FontMetricProfile {
        family: "Segoe UI",
        style_class: FontStyleClass::Sans,
        units_per_em: 2048,
        ascender_ratio: 0.930,
        descender_ratio: -0.210,
        x_height_ratio: 0.500,
        cap_height_ratio: 0.700,
        ideographic_em_ratio: 0.880,
        math_axis_ratio: 0.270,
        avg_advance_ratio: 0.500,
    },
    FontMetricProfile {
        family: "Helvetica Neue",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.952,
        descender_ratio: -0.213,
        x_height_ratio: 0.517,
        cap_height_ratio: 0.714,
        ideographic_em_ratio: 0.890,
        math_axis_ratio: 0.275,
        avg_advance_ratio: 0.520,
    },
    FontMetricProfile {
        family: "Liberation Sans",
        style_class: FontStyleClass::Sans,
        units_per_em: 2048,
        ascender_ratio: 0.905,
        descender_ratio: -0.212,
        x_height_ratio: 0.528,
        cap_height_ratio: 0.716,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.275,
        avg_advance_ratio: 0.520,
    },
    FontMetricProfile {
        family: "Noto Sans",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.920,
        descender_ratio: -0.240,
        x_height_ratio: 0.536,
        cap_height_ratio: 0.714,
        ideographic_em_ratio: 0.890,
        math_axis_ratio: 0.280,
        avg_advance_ratio: 0.525,
    },
    FontMetricProfile {
        family: "DejaVu Sans Mono",
        style_class: FontStyleClass::Monospace,
        units_per_em: 2048,
        ascender_ratio: 0.928,
        descender_ratio: -0.236,
        x_height_ratio: 0.547,
        cap_height_ratio: 0.729,
        ideographic_em_ratio: 0.900,
        math_axis_ratio: 0.290,
        avg_advance_ratio: 0.602,
    },
    FontMetricProfile {
        family: "Consolas",
        style_class: FontStyleClass::Monospace,
        units_per_em: 2048,
        ascender_ratio: 0.743,
        descender_ratio: -0.257,
        x_height_ratio: 0.495,
        cap_height_ratio: 0.638,
        ideographic_em_ratio: 0.850,
        math_axis_ratio: 0.265,
        avg_advance_ratio: 0.550,
    },
    FontMetricProfile {
        family: "Menlo",
        style_class: FontStyleClass::Monospace,
        units_per_em: 2048,
        ascender_ratio: 0.928,
        descender_ratio: -0.236,
        x_height_ratio: 0.546,
        cap_height_ratio: 0.729,
        ideographic_em_ratio: 0.900,
        math_axis_ratio: 0.285,
        avg_advance_ratio: 0.602,
    },
    // --- International Scripts (Arabic, Hebrew, Devanagari, Thai) ---
    FontMetricProfile {
        family: "Noto Sans Arabic",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.920,
        descender_ratio: -0.280,
        x_height_ratio: 0.480,
        cap_height_ratio: 0.680,
        ideographic_em_ratio: 0.860,
        math_axis_ratio: 0.260,
        avg_advance_ratio: 0.480,
    },
    FontMetricProfile {
        family: "Noto Naskh Arabic",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.900,
        descender_ratio: -0.300,
        x_height_ratio: 0.460,
        cap_height_ratio: 0.660,
        ideographic_em_ratio: 0.850,
        math_axis_ratio: 0.255,
        avg_advance_ratio: 0.470,
    },
    FontMetricProfile {
        family: "Noto Sans Hebrew",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.890,
        descender_ratio: -0.230,
        x_height_ratio: 0.520,
        cap_height_ratio: 0.680,
        ideographic_em_ratio: 0.870,
        math_axis_ratio: 0.270,
        avg_advance_ratio: 0.510,
    },
    FontMetricProfile {
        family: "Noto Serif Hebrew",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.890,
        descender_ratio: -0.230,
        x_height_ratio: 0.505,
        cap_height_ratio: 0.670,
        ideographic_em_ratio: 0.865,
        math_axis_ratio: 0.265,
        avg_advance_ratio: 0.500,
    },
    FontMetricProfile {
        family: "Noto Sans Devanagari",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.940,
        descender_ratio: -0.280,
        x_height_ratio: 0.560,
        cap_height_ratio: 0.720,
        ideographic_em_ratio: 0.890,
        math_axis_ratio: 0.285,
        avg_advance_ratio: 0.560,
    },
    FontMetricProfile {
        family: "Noto Serif Devanagari",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.930,
        descender_ratio: -0.280,
        x_height_ratio: 0.545,
        cap_height_ratio: 0.710,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.280,
        avg_advance_ratio: 0.550,
    },
    FontMetricProfile {
        family: "Noto Sans Thai",
        style_class: FontStyleClass::Sans,
        units_per_em: 1000,
        ascender_ratio: 0.950,
        descender_ratio: -0.260,
        x_height_ratio: 0.510,
        cap_height_ratio: 0.700,
        ideographic_em_ratio: 0.875,
        math_axis_ratio: 0.270,
        avg_advance_ratio: 0.500,
    },
    FontMetricProfile {
        family: "Noto Serif Thai",
        style_class: FontStyleClass::Serif,
        units_per_em: 1000,
        ascender_ratio: 0.940,
        descender_ratio: -0.260,
        x_height_ratio: 0.495,
        cap_height_ratio: 0.690,
        ideographic_em_ratio: 0.870,
        math_axis_ratio: 0.265,
        avg_advance_ratio: 0.495,
    },
    // --- Math & Technical Symbols ---
    FontMetricProfile {
        family: "Cambria Math",
        style_class: FontStyleClass::Math,
        units_per_em: 2048,
        ascender_ratio: 0.950,
        descender_ratio: -0.222,
        x_height_ratio: 0.467,
        cap_height_ratio: 0.667,
        ideographic_em_ratio: 0.860,
        math_axis_ratio: 0.250,
        avg_advance_ratio: 0.550,
    },
    FontMetricProfile {
        family: "STIX Two Math",
        style_class: FontStyleClass::Math,
        units_per_em: 1000,
        ascender_ratio: 0.920,
        descender_ratio: -0.230,
        x_height_ratio: 0.450,
        cap_height_ratio: 0.662,
        ideographic_em_ratio: 0.855,
        math_axis_ratio: 0.258,
        avg_advance_ratio: 0.540,
    },
    FontMetricProfile {
        family: "Noto Sans Math",
        style_class: FontStyleClass::Math,
        units_per_em: 1000,
        ascender_ratio: 0.920,
        descender_ratio: -0.240,
        x_height_ratio: 0.510,
        cap_height_ratio: 0.710,
        ideographic_em_ratio: 0.885,
        math_axis_ratio: 0.272,
        avg_advance_ratio: 0.550,
    },
    // --- Emoji ---
    FontMetricProfile {
        family: "Noto Color Emoji",
        style_class: FontStyleClass::Emoji,
        units_per_em: 1000,
        ascender_ratio: 0.950,
        descender_ratio: -0.250,
        x_height_ratio: 0.700,
        cap_height_ratio: 0.850,
        ideographic_em_ratio: 0.950,
        math_axis_ratio: 0.350,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Segoe UI Emoji",
        style_class: FontStyleClass::Emoji,
        units_per_em: 2048,
        ascender_ratio: 0.940,
        descender_ratio: -0.240,
        x_height_ratio: 0.680,
        cap_height_ratio: 0.840,
        ideographic_em_ratio: 0.940,
        math_axis_ratio: 0.350,
        avg_advance_ratio: 1.000,
    },
    FontMetricProfile {
        family: "Apple Color Emoji",
        style_class: FontStyleClass::Emoji,
        units_per_em: 1000,
        ascender_ratio: 0.940,
        descender_ratio: -0.240,
        x_height_ratio: 0.690,
        cap_height_ratio: 0.850,
        ideographic_em_ratio: 0.940,
        math_axis_ratio: 0.350,
        avg_advance_ratio: 1.000,
    },
];

/// Normalize common Hancom / Korean / OS font aliases to canonical catalog family names.
pub fn normalize_font_alias(name: &str) -> &str {
    let trimmed = name.trim();
    match trimmed {
        "HCR Batang" | "HCR Batang LVT" | "함초롬바탕 확장" | "함초롬바탕 확장B" => {
            "함초롬바탕"
        }
        "HCR Dotum" | "HCR Dotum LVT" | "함초롬돋움 확장" | "함초롬돋움 확장B" => {
            "함초롬돋움"
        }
        "Batang" | "BatangChe" | "바탕체" | "신명조" | "휴먼명조" => "바탕",
        "Dotum" | "DotumChe" | "돋움체" => "돋움",
        "Gulim" | "GulimChe" | "굴림체" => "굴림",
        "Malgun Gothic" | "MalgunGothic" => "맑은 고딕",
        "NanumMyeongjo" | "나눔명조체" => "나눔명조",
        "NanumGothic" | "나눔고딕체" => "나눔고딕",
        "Times" | "Times-Roman" => "Times New Roman",
        "Helvetica" => "Helvetica Neue",
        "Courier New" | "Courier" => "DejaVu Sans Mono",
        _ => trimmed,
    }
}

/// Infer the [`FontStyleClass`] of an arbitrary font name from catalog lookup or naming keywords.
pub fn infer_font_style_class(name: &str) -> FontStyleClass {
    let canonical = normalize_font_alias(name);
    if let Some(p) = lookup_font_metric_profile(canonical) {
        return p.style_class;
    }
    let lower = canonical.to_ascii_lowercase();
    if lower.contains("emoji") {
        FontStyleClass::Emoji
    } else if lower.contains("math") || lower.contains("stix") || lower.contains("symbol") {
        FontStyleClass::Math
    } else if lower.contains("mono")
        || lower.contains("code")
        || lower.contains("console")
        || lower.contains("courier")
        || canonical.contains("고정폭")
        || canonical.contains("체")
            && (canonical.contains("바탕체") || canonical.contains("굴림체"))
    {
        FontStyleClass::Monospace
    } else if lower.contains("sans")
        || lower.contains("gothic")
        || lower.contains("dotum")
        || lower.contains("gulim")
        || lower.contains("arial")
        || lower.contains("helvetica")
        || lower.contains("calibri")
        || lower.contains("segoe")
        || canonical.contains("돋움")
        || canonical.contains("고딕")
        || canonical.contains("굴림")
    {
        FontStyleClass::Sans
    } else {
        FontStyleClass::Serif
    }
}

/// Look up exact [`FontMetricProfile`] in [`FONT_METRIC_CATALOG`] (case-insensitive + alias-aware).
pub fn lookup_font_metric_profile(name: &str) -> Option<FontMetricProfile> {
    let canonical = normalize_font_alias(name);
    FONT_METRIC_CATALOG
        .iter()
        .find(|p| p.family.eq_ignore_ascii_case(canonical))
        .copied()
}

/// Return a style-appropriate default [`FontMetricProfile`] when a custom document font
/// is not listed in the built-in catalog.
pub fn fallback_metric_profile(style: FontStyleClass, is_cjk: bool) -> FontMetricProfile {
    let target_name = match (style, is_cjk) {
        (FontStyleClass::Emoji, _) => "Noto Color Emoji",
        (FontStyleClass::Math, _) => "STIX Two Math",
        (FontStyleClass::Monospace, _) => "DejaVu Sans Mono",
        (FontStyleClass::Sans, true) => "Noto Sans CJK KR",
        (FontStyleClass::Serif, true) => "Noto Serif CJK KR",
        (FontStyleClass::Sans, false) => "Noto Sans",
        (FontStyleClass::Serif, false) => "Noto Serif",
    };
    lookup_font_metric_profile(target_name).unwrap_or(FONT_METRIC_CATALOG[0])
}

/// Return the ordered OS fallback family list for `(script_block, style_class, os_profile)`.
pub fn os_fallback_stack(
    block: UnicodeScriptBlock,
    style: FontStyleClass,
    os: OsPlatformProfile,
) -> &'static [&'static str] {
    let is_sans = matches!(style, FontStyleClass::Sans);
    let is_mono = matches!(style, FontStyleClass::Monospace);

    match block {
        UnicodeScriptBlock::Hangul | UnicodeScriptBlock::CjkPunctuation => match (os, is_sans) {
            (OsPlatformProfile::Windows, true) => {
                &["맑은 고딕", "함초롬돋움", "돋움", "Noto Sans CJK KR"]
            }
            (OsPlatformProfile::Windows, false) => {
                &["함초롬바탕", "바탕", "나눔명조", "Noto Serif CJK KR"]
            }
            (OsPlatformProfile::MacOs, true) => {
                &["Apple SD Gothic Neo", "나눔고딕", "Noto Sans CJK KR"]
            }
            (OsPlatformProfile::MacOs, false) => &["AppleMyungjo", "나눔명조", "Noto Serif CJK KR"],
            (OsPlatformProfile::HancomNative, true) => {
                &["함초롬돋움", "맑은 고딕", "Noto Sans CJK KR"]
            }
            (OsPlatformProfile::HancomNative, false) => {
                &["함초롬바탕", "바탕", "Noto Serif CJK KR"]
            }
            (OsPlatformProfile::Linux | OsPlatformProfile::WasmPortable, true) => {
                &["Noto Sans CJK KR", "나눔고딕", "맑은 고딕"]
            }
            (OsPlatformProfile::Linux | OsPlatformProfile::WasmPortable, false) => {
                &["Noto Serif CJK KR", "나눔명조", "함초롬바탕"]
            }
        },
        UnicodeScriptBlock::Hanja => match (os, is_sans) {
            (OsPlatformProfile::Windows, true) => &["맑은 고딕", "Noto Sans CJK KR", "Yu Gothic"],
            (OsPlatformProfile::Windows, false) => &["함초롬바탕", "바탕", "Noto Serif CJK KR"],
            (OsPlatformProfile::MacOs, true) => {
                &["Apple SD Gothic Neo", "Hiragino Sans", "Noto Sans CJK KR"]
            }
            (OsPlatformProfile::MacOs, false) => {
                &["AppleMyungjo", "Hiragino Mincho ProN", "Noto Serif CJK KR"]
            }
            (_, true) => &["Noto Sans CJK KR", "Noto Sans CJK JP", "맑은 고딕"],
            (_, false) => &["Noto Serif CJK KR", "Noto Serif CJK JP", "함초롬바탕"],
        },
        UnicodeScriptBlock::Kana => match (os, is_sans) {
            (OsPlatformProfile::Windows, true) => &["Yu Gothic", "Noto Sans CJK JP", "맑은 고딕"],
            (OsPlatformProfile::Windows, false) => {
                &["Yu Mincho", "Noto Serif CJK JP", "함초롬바탕"]
            }
            (OsPlatformProfile::MacOs, true) => &["Hiragino Sans", "Noto Sans CJK JP"],
            (OsPlatformProfile::MacOs, false) => &["Hiragino Mincho ProN", "Noto Serif CJK JP"],
            (_, true) => &["Noto Sans CJK JP", "Yu Gothic", "Hiragino Sans"],
            (_, false) => &["Noto Serif CJK JP", "Yu Mincho", "Hiragino Mincho ProN"],
        },
        UnicodeScriptBlock::Latin | UnicodeScriptBlock::CommonPunctuation => {
            if is_mono {
                match os {
                    OsPlatformProfile::Windows => &["Consolas", "DejaVu Sans Mono"],
                    OsPlatformProfile::MacOs => &["Menlo", "DejaVu Sans Mono"],
                    _ => &["DejaVu Sans Mono", "Consolas", "Menlo"],
                }
            } else if is_sans {
                match os {
                    OsPlatformProfile::Windows => &["Calibri", "Arial", "Segoe UI", "Noto Sans"],
                    OsPlatformProfile::MacOs => &["Helvetica Neue", "Arial", "Noto Sans"],
                    _ => &["Liberation Sans", "Noto Sans", "Arial"],
                }
            } else {
                match os {
                    OsPlatformProfile::Windows => &["Times New Roman", "Georgia", "Noto Serif"],
                    OsPlatformProfile::MacOs => &["Times New Roman", "Georgia", "Noto Serif"],
                    _ => &["Liberation Serif", "Noto Serif", "Times New Roman"],
                }
            }
        }
        UnicodeScriptBlock::Greek | UnicodeScriptBlock::Cyrillic => {
            if is_sans {
                &["Noto Sans", "Liberation Sans", "Segoe UI", "Arial"]
            } else {
                &[
                    "Noto Serif",
                    "Liberation Serif",
                    "Times New Roman",
                    "Georgia",
                ]
            }
        }
        UnicodeScriptBlock::Arabic => {
            if is_sans {
                &["Noto Sans Arabic", "Segoe UI", "Noto Naskh Arabic"]
            } else {
                &["Noto Naskh Arabic", "Noto Sans Arabic", "Times New Roman"]
            }
        }
        UnicodeScriptBlock::Hebrew => {
            if is_sans {
                &["Noto Sans Hebrew", "Arial", "Noto Serif Hebrew"]
            } else {
                &["Noto Serif Hebrew", "Noto Sans Hebrew", "Times New Roman"]
            }
        }
        UnicodeScriptBlock::Devanagari => {
            if is_sans {
                &["Noto Sans Devanagari", "Noto Serif Devanagari"]
            } else {
                &["Noto Serif Devanagari", "Noto Sans Devanagari"]
            }
        }
        UnicodeScriptBlock::Thai => {
            if is_sans {
                &["Noto Sans Thai", "Noto Serif Thai"]
            } else {
                &["Noto Serif Thai", "Noto Sans Thai"]
            }
        }
        UnicodeScriptBlock::MathSymbols => match os {
            OsPlatformProfile::Windows => &["Cambria Math", "STIX Two Math", "Noto Sans Math"],
            OsPlatformProfile::MacOs => &["STIX Two Math", "Cambria Math", "Noto Sans Math"],
            _ => &["STIX Two Math", "Noto Sans Math", "Cambria Math"],
        },
        UnicodeScriptBlock::BoxDrawing => match os {
            OsPlatformProfile::Windows => &["Consolas", "DejaVu Sans Mono", "맑은 고딕"],
            OsPlatformProfile::MacOs => &["Menlo", "DejaVu Sans Mono", "Apple SD Gothic Neo"],
            _ => &["DejaVu Sans Mono", "Noto Sans Mono", "Noto Sans CJK KR"],
        },
        UnicodeScriptBlock::Emoji => match os {
            OsPlatformProfile::Windows => &["Segoe UI Emoji", "Noto Color Emoji"],
            OsPlatformProfile::MacOs => &["Apple Color Emoji", "Noto Color Emoji"],
            _ => &["Noto Color Emoji", "Segoe UI Emoji", "Apple Color Emoji"],
        },
        UnicodeScriptBlock::PrivateUse | UnicodeScriptBlock::Unknown => {
            if is_sans {
                &["함초롬돋움", "Noto Sans CJK KR", "Noto Sans"]
            } else {
                &["함초롬바탕", "Noto Serif CJK KR", "Noto Serif"]
            }
        }
    }
}

// ============================================================================
// Metric-Matched Optical `size-adjust` Normalizer
// ============================================================================

/// Optical metric alignment strategy governing how fallback fonts are scaled to match
/// the primary document font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum MetricMatchMode {
    /// Match lowercase `x-height` (`primary.x_height / fallback.x_height`) — ideal for
    /// Latin/Greek/Cyrillic runs blended inside English/European body prose.
    XHeight,
    /// Match uppercase `cap-height` (`primary.cap_height / fallback.cap_height`).
    CapHeight,
    /// Match square ideographic `em-box` height (`primary.ideographic_em / fallback.ideographic_em`) —
    /// ideal for Hangul/Hanja/Kana/BoxDrawing/Emoji runs.
    EmBoxHeight,
    /// Blended Korean/CJK + Latin optical matching (`0.55 * cap_ratio + 0.45 * x_height_ratio`),
    /// calibrated so Latin embedded inside Korean (`한글 English`) never looks undersized
    /// (like raw `Times New Roman` at `x_height = 0.448` against `함초롬바탕` `0.520`)!
    #[default]
    BlendedCjkLatin,
    /// Align mathematical operator axis (`+`, `=`, `−`, `∑`) with the primary font's optical midline.
    MathAxisCenter,
    /// Disable optical `size-adjust` normalization (`size_adjust = 1.0`, `baseline_shift = 0.0`).
    Disabled,
}

/// Configuration for the multi-script font fallback chain & metric-matched normalizer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontFallbackConfig {
    /// Target OS fallback stack profile.
    pub os_profile: OsPlatformProfile,
    /// Optical metric matching mode.
    pub metric_match_mode: MetricMatchMode,
    /// Lower optical safety clamp on `size_adjust_factor` (default `0.78`).
    pub min_size_adjust: f64,
    /// Upper optical safety clamp on `size_adjust_factor` (default `1.28`).
    pub max_size_adjust: f64,
    /// Enable automatic vertical baseline shift to align mixed CJK/Latin/Math axes.
    pub enable_baseline_alignment: bool,
    /// Optional explicit script-to-font overrides (highest priority ahead of Hancom `FontRef`).
    pub script_overrides: BTreeMap<UnicodeScriptBlock, String>,
}

impl Default for FontFallbackConfig {
    fn default() -> Self {
        Self::publication_default()
    }
}

impl FontFallbackConfig {
    /// Standard publication configuration (`Linux`/portable stack, `BlendedCjkLatin` normalization).
    pub fn publication_default() -> Self {
        Self {
            os_profile: OsPlatformProfile::Linux,
            metric_match_mode: MetricMatchMode::BlendedCjkLatin,
            min_size_adjust: 0.78,
            max_size_adjust: 1.28,
            enable_baseline_alignment: true,
            script_overrides: BTreeMap::new(),
        }
    }

    /// Windows Hancom Office compatible fallback stack.
    pub fn windows_hancom() -> Self {
        Self {
            os_profile: OsPlatformProfile::Windows,
            metric_match_mode: MetricMatchMode::BlendedCjkLatin,
            min_size_adjust: 0.80,
            max_size_adjust: 1.25,
            enable_baseline_alignment: true,
            script_overrides: BTreeMap::new(),
        }
    }

    /// macOS fallback stack.
    pub fn macos_editorial() -> Self {
        Self {
            os_profile: OsPlatformProfile::MacOs,
            metric_match_mode: MetricMatchMode::BlendedCjkLatin,
            min_size_adjust: 0.80,
            max_size_adjust: 1.25,
            enable_baseline_alignment: true,
            script_overrides: BTreeMap::new(),
        }
    }

    /// Add a script-specific primary font override (e.g., pinning `MathSymbols` to `"STIX Two Math"`).
    pub fn with_override(mut self, block: UnicodeScriptBlock, family: impl Into<String>) -> Self {
        self.script_overrides.insert(block, family.into());
        self
    }
}

/// Output of computing metric-matched optical `size-adjust` and baseline shift between a
/// primary anchor font and a resolved fallback font for a specific script block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MetricAdjustmentResult {
    /// Multiplicative optical font-size adjustment factor (e.g. `1.08` for Times New Roman inside 함초롬바탕).
    pub size_adjust_factor: f64,
    /// Net effective font size in CSS px (`base_size_px * rel_size * size_adjust_factor`).
    pub effective_size_px: f64,
    /// Vertical baseline shift in CSS px (negative = raised upward in Y-down coordinates).
    pub baseline_shift_px: f64,
    /// Effective [`MetricMatchMode`] chosen for this script block.
    pub mode_used: MetricMatchMode,
}

/// Compute optical `size_adjust_factor` and `baseline_shift_px` normalizing `target_profile`
/// against `primary_profile` for `script_block` at `base_size_px`.
pub fn compute_metric_matched_adjustment(
    primary_profile: FontMetricProfile,
    target_profile: FontMetricProfile,
    script_block: UnicodeScriptBlock,
    base_size_px: f64,
    rel_size_percent: u8,
    char_offset_percent: i8,
    config: &FontFallbackConfig,
) -> MetricAdjustmentResult {
    let rel_mult = f64::from(rel_size_percent.clamp(10, 250)) / 100.0;
    let nominal_size = (base_size_px * rel_mult).max(1.0);
    let user_offset_px = -(base_size_px * (f64::from(char_offset_percent) / 100.0));

    if config.metric_match_mode == MetricMatchMode::Disabled
        || primary_profile
            .family
            .eq_ignore_ascii_case(target_profile.family)
    {
        return MetricAdjustmentResult {
            size_adjust_factor: 1.0,
            effective_size_px: nominal_size,
            baseline_shift_px: user_offset_px,
            mode_used: config.metric_match_mode,
        };
    }

    // Select the most appropriate optical axis automatically for specialized blocks
    let effective_mode = match script_block {
        UnicodeScriptBlock::MathSymbols => MetricMatchMode::MathAxisCenter,
        UnicodeScriptBlock::Emoji | UnicodeScriptBlock::BoxDrawing => MetricMatchMode::EmBoxHeight,
        UnicodeScriptBlock::Hangul | UnicodeScriptBlock::Hanja | UnicodeScriptBlock::Kana => {
            MetricMatchMode::EmBoxHeight
        }
        _ => config.metric_match_mode,
    };

    let raw_factor = match effective_mode {
        MetricMatchMode::XHeight => safe_ratio(
            primary_profile.x_height_ratio,
            target_profile.x_height_ratio,
        ),
        MetricMatchMode::CapHeight => safe_ratio(
            primary_profile.cap_height_ratio,
            target_profile.cap_height_ratio,
        ),
        MetricMatchMode::EmBoxHeight => safe_ratio(
            primary_profile.ideographic_em_ratio,
            target_profile.ideographic_em_ratio,
        ),
        MetricMatchMode::BlendedCjkLatin => {
            let cap_r = safe_ratio(
                primary_profile.cap_height_ratio,
                target_profile.cap_height_ratio,
            );
            let x_r = safe_ratio(
                primary_profile.x_height_ratio,
                target_profile.x_height_ratio,
            );
            // Weight cap-height slightly higher for CJK+Latin parity so uppercase acronyms
            // (`HWP`, `PDF`, `API`) align optically with Hangul squares without oversized lowercase.
            0.55 * cap_r + 0.45 * x_r
        }
        MetricMatchMode::MathAxisCenter => {
            // Scale math glyphs by cap-height parity (clamped gently) so operators and variables match prose
            let cap_r = safe_ratio(
                primary_profile.cap_height_ratio,
                target_profile.cap_height_ratio,
            );
            let x_r = safe_ratio(
                primary_profile.x_height_ratio,
                target_profile.x_height_ratio,
            );
            0.60 * cap_r + 0.40 * x_r
        }
        MetricMatchMode::Disabled => 1.0,
    };

    let min_sa = config.min_size_adjust.clamp(0.50, 1.0);
    let max_sa = config.max_size_adjust.clamp(1.0, 1.80);
    let size_adjust_factor = raw_factor.clamp(min_sa, max_sa);
    let effective_size_px = nominal_size * size_adjust_factor;

    // Optical baseline shift aligning visual midlines / math axes cleanly
    let optical_shift_px = if config.enable_baseline_alignment {
        match script_block {
            UnicodeScriptBlock::MathSymbols => {
                // Raise/lower math run so target math_axis matches primary optical midline
                let primary_axis = primary_profile.math_axis_ratio * base_size_px;
                let target_axis = target_profile.math_axis_ratio * effective_size_px;
                (target_axis - primary_axis).clamp(-base_size_px * 0.12, base_size_px * 0.12)
            }
            UnicodeScriptBlock::Emoji | UnicodeScriptBlock::BoxDrawing => {
                // Center em-box vertically inside primary ascender-descender span
                let primary_mid = (primary_profile.ascender_ratio
                    + primary_profile.descender_ratio)
                    * 0.5
                    * base_size_px;
                let target_mid = (target_profile.ascender_ratio + target_profile.descender_ratio)
                    * 0.5
                    * effective_size_px;
                (target_mid - primary_mid).clamp(-base_size_px * 0.15, base_size_px * 0.15)
            }
            UnicodeScriptBlock::Latin
            | UnicodeScriptBlock::Greek
            | UnicodeScriptBlock::Cyrillic => {
                // Subtle baseline harmonization when primary is CJK (high ascender 0.88, small descender -0.12)
                // and target is Latin (deeper descender -0.216)
                let desc_diff = (primary_profile.descender_ratio - target_profile.descender_ratio)
                    * 0.25
                    * base_size_px;
                (-desc_diff).clamp(-base_size_px * 0.06, base_size_px * 0.06)
            }
            _ => 0.0,
        }
    } else {
        0.0
    };

    MetricAdjustmentResult {
        size_adjust_factor,
        effective_size_px,
        baseline_shift_px: user_offset_px + optical_shift_px,
        mode_used: effective_mode,
    }
}

#[inline]
fn safe_ratio(num: f64, den: f64) -> f64 {
    if den <= 1e-6 { 1.0 } else { num / den }
}

// ============================================================================
// Resolved Cascade & Run Segmenter
// ============================================================================

/// Fully resolved font cascade & optical metrics for a single character or homogeneous run.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFontChoice {
    /// Detected fine-grained Unicode script/block.
    pub script_block: UnicodeScriptBlock,
    /// Hancom 7-language slot used (`Hangul`, `Latin`, `Hanja`, `Japanese`, `Other`, `Symbol`, `User`).
    pub hancom_slot: ScriptGroup,
    /// Document `font_id` from [`FontRef`].
    pub font_id: u16,
    /// Primary chosen font family name (first item in `fallback_chain`).
    pub primary_family: String,
    /// Full ordered deduplicated fallback chain (`[primary, hancom_slot, os_fallbacks...]`).
    pub fallback_chain: Vec<String>,
    /// CSS-ready comma-separated `font-family` string with generic family terminator.
    pub css_font_family: String,
    /// Resolved style lineage (`Serif`, `Sans`, `Monospace`, `Math`, `Emoji`).
    pub style_class: FontStyleClass,
    /// Metric profile of `primary_family`.
    pub metric_profile: FontMetricProfile,
    /// Converted renderer [`OpenTypeFontMetrics`].
    pub opentype_metrics: OpenTypeFontMetrics,
    /// Optical metric-matched `size-adjust` & baseline shift results.
    pub metric_adjustment: MetricAdjustmentResult,
}

/// A contiguous UTF-8 text run sharing identical resolved font cascade and optical scaling.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFallbackRun {
    /// 0-based start character index in the source string.
    pub char_start: usize,
    /// Number of Unicode scalar values in this run.
    pub char_len: usize,
    /// UTF-8 text slice of this run.
    pub text: String,
    /// Resolved font choice & metric adjustment for this run.
    pub choice: ResolvedFontChoice,
}

/// Summary telemetry across all fallback runs in a line or paragraph.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FallbackCascadeSummary {
    /// Total runs emitted.
    pub run_count: usize,
    /// Number of distinct Unicode script blocks encountered.
    pub distinct_script_blocks: usize,
    /// Number of distinct Hancom 7-language slots activated.
    pub distinct_hancom_slots: usize,
    /// Minimum `size_adjust_factor` applied across all runs.
    pub min_size_adjust: f64,
    /// Maximum `size_adjust_factor` applied across all runs.
    pub max_size_adjust: f64,
    /// Character counts per [`UnicodeScriptBlock`] tag (ordered deterministically).
    pub chars_by_script: BTreeMap<String, usize>,
}

/// Multi-script font fallback & metric-matched cascade resolver.
#[derive(Debug, Clone)]
pub struct FontFallbackResolver {
    config: FontFallbackConfig,
}

impl Default for FontFallbackResolver {
    fn default() -> Self {
        Self::new(FontFallbackConfig::default())
    }
}

impl FontFallbackResolver {
    /// Create a new resolver with `config`.
    pub fn new(config: FontFallbackConfig) -> Self {
        Self { config }
    }

    /// Borrow the active configuration.
    #[inline]
    pub fn config(&self) -> &FontFallbackConfig {
        &self.config
    }

    /// Resolve the primary anchor [`FontMetricProfile`] from `font_ref.hangul` (or `latin` if empty).
    pub fn primary_anchor_profile(&self, font_ref: &FontRef) -> FontMetricProfile {
        let primary_name = if !font_ref.hangul.font_name.trim().is_empty() {
            font_ref.hangul.font_name.as_str()
        } else {
            font_ref.latin.font_name.as_str()
        };
        let style = infer_font_style_class(primary_name);
        lookup_font_metric_profile(primary_name)
            .unwrap_or_else(|| fallback_metric_profile(style, true))
    }

    /// Resolve a single character `ch` through Hancom's 7-language [`FontRef`], OS fallback
    /// stacks, and optical metric-matched `size-adjust` normalizer.
    pub fn resolve_char(
        &self,
        ch: char,
        font_ref: &FontRef,
        base_size_px: f64,
        inherited_block: Option<UnicodeScriptBlock>,
    ) -> ResolvedFontChoice {
        let mut block = classify_unicode_script_block(ch);
        if block == UnicodeScriptBlock::CommonPunctuation
            && let Some(prev_b) = inherited_block
            && !matches!(
                prev_b,
                UnicodeScriptBlock::Emoji | UnicodeScriptBlock::BoxDrawing
            )
        {
            // Inherit surrounding script context for common spaces/punctuation to avoid
            // needless font switches mid-phrase while keeping metrics uniform.
            block = prev_b;
        }

        let hancom_slot = block.to_hancom_script_group();
        let slot_spec = font_ref.slot(hancom_slot);

        let anchor_profile = self.primary_anchor_profile(font_ref);
        let base_style = anchor_profile.style_class;
        let effective_style = match block {
            UnicodeScriptBlock::MathSymbols => FontStyleClass::Math,
            UnicodeScriptBlock::Emoji => FontStyleClass::Emoji,
            UnicodeScriptBlock::BoxDrawing => FontStyleClass::Monospace,
            _ => {
                if !slot_spec.font_name.trim().is_empty() {
                    infer_font_style_class(&slot_spec.font_name)
                } else {
                    base_style
                }
            }
        };

        // Build ordered deduplicated fallback chain:
        // 1. Explicit per-script user override (if configured)
        // 2. Specialized script stack first for scripts that general Hangul/Latin fonts rarely cover
        //    (Arabic, Hebrew, Devanagari, Thai, Emoji, BoxDrawing, MathSymbols), else Hancom slot first
        // 3. Remaining OS fallback stack matching style lineage
        let mut chain: Vec<String> = Vec::with_capacity(6);
        let mut push_unique = |name: &str| {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !chain.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
                chain.push(trimmed.to_string());
            }
        };

        if let Some(ov) = self.config.script_overrides.get(&block) {
            push_unique(ov);
        }

        let os_stack = os_fallback_stack(block, effective_style, self.config.os_profile);
        let specialized_os_first = matches!(
            block,
            UnicodeScriptBlock::Arabic
                | UnicodeScriptBlock::Hebrew
                | UnicodeScriptBlock::Devanagari
                | UnicodeScriptBlock::Thai
                | UnicodeScriptBlock::Emoji
                | UnicodeScriptBlock::BoxDrawing
        );

        if specialized_os_first {
            for &fam in os_stack {
                push_unique(fam);
            }
            push_unique(&slot_spec.font_name);
        } else {
            push_unique(&slot_spec.font_name);
            for &fam in os_stack {
                push_unique(fam);
            }
        }

        let primary_family = chain
            .first()
            .cloned()
            .unwrap_or_else(|| "Noto Serif CJK KR".to_string());

        let target_profile = lookup_font_metric_profile(&primary_family)
            .unwrap_or_else(|| fallback_metric_profile(effective_style, block.is_cjk_em_box()));

        let metric_adjustment = compute_metric_matched_adjustment(
            anchor_profile,
            target_profile,
            block,
            base_size_px,
            slot_spec.rel_size_percent,
            slot_spec.char_offset_percent,
            &self.config,
        );

        let css_font_family = format_css_font_stack(&chain, effective_style);

        ResolvedFontChoice {
            script_block: block,
            hancom_slot,
            font_id: slot_spec.font_id,
            primary_family,
            fallback_chain: chain,
            css_font_family,
            style_class: effective_style,
            metric_profile: target_profile,
            opentype_metrics: target_profile.to_opentype_metrics(),
            metric_adjustment,
        }
    }

    /// Segment an arbitrary mixed-script UTF-8 string into minimal contiguous
    /// [`ResolvedFallbackRun`]s with complete metric-matched optical adjustments.
    pub fn resolve_runs(
        &self,
        text: &str,
        font_ref: &FontRef,
        base_size_px: f64,
    ) -> (Vec<ResolvedFallbackRun>, FallbackCascadeSummary) {
        let mut runs: Vec<ResolvedFallbackRun> = Vec::new();
        let mut inherited: Option<UnicodeScriptBlock> = None;
        let mut chars_by_script: BTreeMap<String, usize> = BTreeMap::new();
        let mut seen_slots: [bool; ScriptGroup::COUNT] = [false; ScriptGroup::COUNT];
        let mut min_sa = f64::INFINITY;
        let mut max_sa = 0.0f64;

        for (char_idx, ch) in text.chars().enumerate() {
            let choice = self.resolve_char(ch, font_ref, base_size_px, inherited);
            if choice.script_block != UnicodeScriptBlock::CommonPunctuation {
                inherited = Some(choice.script_block);
            }

            *chars_by_script
                .entry(choice.script_block.tag().to_string())
                .or_insert(0) += 1;
            seen_slots[choice.hancom_slot.index()] = true;
            let sa = choice.metric_adjustment.size_adjust_factor;
            if sa < min_sa {
                min_sa = sa;
            }
            if sa > max_sa {
                max_sa = sa;
            }

            let can_merge = runs.last().is_some_and(|prev| {
                prev.choice.script_block == choice.script_block
                    && prev.choice.hancom_slot == choice.hancom_slot
                    && prev.choice.primary_family == choice.primary_family
            });

            if can_merge {
                if let Some(last) = runs.last_mut() {
                    last.text.push(ch);
                    last.char_len += 1;
                }
            } else {
                let mut s = String::new();
                s.push(ch);
                runs.push(ResolvedFallbackRun {
                    char_start: char_idx,
                    char_len: 1,
                    text: s,
                    choice,
                });
            }
        }

        let summary = FallbackCascadeSummary {
            run_count: runs.len(),
            distinct_script_blocks: chars_by_script.len(),
            distinct_hancom_slots: seen_slots.iter().filter(|&&b| b).count(),
            min_size_adjust: if min_sa.is_finite() { min_sa } else { 1.0 },
            max_size_adjust: if max_sa > 0.0 { max_sa } else { 1.0 },
            chars_by_script,
        };

        (runs, summary)
    }
}

/// Format a font family chain into a valid CSS `font-family` declaration with quoted multi-word
/// names and an appropriate generic family terminator (`serif`, `sans-serif`, `monospace`, `math`).
pub fn format_css_font_stack(chain: &[String], style: FontStyleClass) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(chain.len() + 1);
    for fam in chain {
        if fam.contains(' ') || !fam.is_ascii() {
            parts.push(format!("'{fam}'"));
        } else {
            parts.push(fam.clone());
        }
    }
    let generic = match style {
        FontStyleClass::Serif => "serif",
        FontStyleClass::Sans => "sans-serif",
        FontStyleClass::Monospace => "monospace",
        FontStyleClass::Math => "math, serif",
        FontStyleClass::Emoji => "emoji, sans-serif",
    };
    parts.push(generic.to_string());
    parts.join(", ")
}
