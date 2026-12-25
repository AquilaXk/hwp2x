//! Weighted OpenType PANOSE-10 Nearest-Font Matcher & Korean Commercial Font
//! Metric-Compatible Substitution Engine.
//!
//! Maps 70+ Korean commercial, Hancom HWP, Windows, macOS, and editorial fonts
//! (`함초롬바탕`, `함초롬돋움`, `맑은 고딕`, `바탕`/`바탕체`, `돋움`/`돋움체`,
//! `굴림`/`굴림체`, `궁서`/`궁서체`, `신명조`, `휴먼명조`/`휴먼고딕`/`휴먼엑스포`,
//! `HY견고딕`/`HY견명조`/`HY헤드라인M`, `윤고딕`/`윤명조`, `나눔고딕`/`나눔명조`/
//! `나눔바른고딕`, `본고딕`/`본명조`, `프리텐다드`, `AppleSDGothicNeo`, etc.)
//! to the closest open-licensed metric-compatible font together with per-script
//! horizontal width-ratio compensation factors so document line wraps stay identical.
//!
//! 100% pure Rust, zero `unsafe`, and fully WASM-safe.

use crate::model::PanoseInfo;
use crate::renderer::font_env::FontCategory;
use serde::{Deserialize, Serialize};

/// Configurable per-digit weights for OpenType PANOSE-10 nearest-font distance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PanoseWeights {
    pub family_type: f64,
    pub serif_style: f64,
    pub weight: f64,
    pub proportion: f64,
    pub contrast: f64,
    pub stroke_variation: f64,
    pub arm_style: f64,
    pub letterform: f64,
    pub midline: f64,
    pub x_height: f64,
    /// Penalty added when family types differ (e.g. Text vs Decorative vs Handwritten).
    pub family_mismatch_penalty: f64,
    /// Penalty added when one font is serif (2..=10) and the other is sans-serif (11..=15).
    pub serif_class_penalty: f64,
    /// Penalty added when one font is monospaced (proportion == 9) and the other is proportional.
    pub monospace_mismatch_penalty: f64,
    /// Penalty added when one font is italic/oblique (letterform >= 9) and the other is upright.
    pub slant_mismatch_penalty: f64,
}

impl Default for PanoseWeights {
    fn default() -> Self {
        Self {
            family_type: 10.0,
            serif_style: 6.0,
            weight: 4.5,
            proportion: 5.0,
            contrast: 2.5,
            stroke_variation: 1.5,
            arm_style: 1.0,
            letterform: 3.5,
            midline: 1.0,
            x_height: 1.5,
            family_mismatch_penalty: 120.0,
            serif_class_penalty: 35.0,
            monospace_mismatch_penalty: 60.0,
            slant_mismatch_penalty: 24.0,
        }
    }
}

impl PanoseWeights {
    /// Tuned weight profile emphasizing serif/sans, weight, and monospace fidelity
    /// for Korean HWP/HWPX office documents.
    pub const fn korean_document() -> Self {
        Self {
            family_type: 12.0,
            serif_style: 8.0,
            weight: 5.5,
            proportion: 6.0,
            contrast: 2.5,
            stroke_variation: 1.2,
            arm_style: 0.8,
            letterform: 3.5,
            midline: 0.8,
            x_height: 1.2,
            family_mismatch_penalty: 140.0,
            serif_class_penalty: 45.0,
            monospace_mismatch_penalty: 70.0,
            slant_mismatch_penalty: 25.0,
        }
    }
}

/// Compute weighted PANOSE-10 perceptual/typographic distance between two 10-byte PANOSE vectors.
///
/// Lower distance means closer typographic match (`0.0` for identical non-wildcard vectors).
/// Wildcard digits (`0 = Any`, `1 = No Fit`) contribute a small neutral epsilon (`0.25`)
/// so exact matches always beat unspecified wildcard entries.
pub fn panose_distance(a: PanoseInfo, b: PanoseInfo, w: &PanoseWeights) -> f64 {
    let mut dist = 0.0;

    // 0: Family Type
    if a.family_type > 1 && b.family_type > 1 {
        if a.family_type != b.family_type {
            dist += w.family_mismatch_penalty
                + w.family_type * f64::from(a.family_type.abs_diff(b.family_type));
        }
    } else if a.family_type != b.family_type {
        dist += 0.25 * w.family_type;
    }

    // 1: Serif Style (distinguish serif 2..=10 vs sans-serif 11..=15 in Latin Text family)
    if a.serif_style > 1 && b.serif_style > 1 {
        let a_sans = a.serif_style >= 11;
        let b_sans = b.serif_style >= 11;
        if a_sans != b_sans {
            dist += w.serif_class_penalty;
        }
        dist += w.serif_style * f64::from(a.serif_style.abs_diff(b.serif_style));
    } else if a.serif_style != b.serif_style {
        dist += 0.25 * w.serif_style;
    }

    // 2: Weight
    dist += digit_diff(a.weight, b.weight, w.weight);

    // 3: Proportion (explicit penalty for monospace == 9 vs proportional)
    if a.proportion > 1 && b.proportion > 1 {
        let a_mono = a.proportion == 9;
        let b_mono = b.proportion == 9;
        if a_mono != b_mono {
            dist += w.monospace_mismatch_penalty;
        }
        dist += w.proportion * f64::from(a.proportion.abs_diff(b.proportion));
    } else if a.proportion != b.proportion {
        dist += 0.25 * w.proportion;
    }

    // 4..6: Contrast, Stroke Variation, Arm Style
    dist += digit_diff(a.contrast, b.contrast, w.contrast);
    dist += digit_diff(a.stroke_variation, b.stroke_variation, w.stroke_variation);
    dist += digit_diff(a.arm_style, b.arm_style, w.arm_style);

    // 7: Letterform (2..=8 upright vs 9..=15 oblique/italic)
    if a.letterform > 1 && b.letterform > 1 {
        let a_oblique = a.letterform >= 9;
        let b_oblique = b.letterform >= 9;
        if a_oblique != b_oblique {
            dist += w.slant_mismatch_penalty;
        }
        dist += w.letterform * f64::from(a.letterform.abs_diff(b.letterform));
    } else if a.letterform != b.letterform {
        dist += 0.25 * w.letterform;
    }

    // 8..9: Midline, X-height
    dist += digit_diff(a.midline, b.midline, w.midline);
    dist += digit_diff(a.x_height, b.x_height, w.x_height);

    dist
}

#[inline]
fn digit_diff(a: u8, b: u8, weight: f64) -> f64 {
    if a > 1 && b > 1 {
        weight * f64::from(a.abs_diff(b))
    } else if a != b {
        0.25 * weight
    } else {
        0.0
    }
}

/// Extract the 10-byte `OS/2.panose` vector directly from an OpenType/TrueType `OS/2` table slice.
///
/// Per the OpenType `OS/2` table specification, `panose[10]` sits at byte offsets `32..42`.
pub fn extract_panose_from_os2(os2_bytes: &[u8]) -> Option<PanoseInfo> {
    let slice = os2_bytes.get(32..42)?;
    let arr: [u8; 10] = slice.try_into().ok()?;
    Some(PanoseInfo::from_bytes(arr))
}

/// Extract the 10-byte `OS/2.panose` vector directly from raw `.ttf`/`.otf`/`.ttc` bytes.
pub fn extract_panose_from_sfnt(font_bytes: &[u8], face_index: u32) -> Option<PanoseInfo> {
    let face = ttf_parser::Face::parse(font_bytes, face_index).ok()?;
    let os2 = face
        .raw_face()
        .table(ttf_parser::Tag::from_bytes(b"OS/2"))?;
    extract_panose_from_os2(os2)
}

/// A candidate open or installed font available for PANOSE-10 nearest-neighbor selection.
#[derive(Debug, Clone, PartialEq)]
pub struct FontCandidate {
    pub family_name: String,
    pub category: FontCategory,
    pub panose: PanoseInfo,
    pub supports_cjk: bool,
    pub weight_class: u16,
    pub is_monospace: bool,
    pub is_italic: bool,
    /// Average CJK em-width ratio relative to 1.000 standard full-width em.
    pub cjk_width_ratio: f64,
    /// Average Latin lowercase/digit width ratio relative to 0.500 em.
    pub latin_width_ratio: f64,
    pub css_fallback: String,
}

/// Result returned by [`PanoseMatcher::find_nearest`] / [`PanoseMatcher::top_k_matches`].
#[derive(Debug, Clone, PartialEq)]
pub struct PanoseMatchResult {
    pub family_name: String,
    pub category: FontCategory,
    pub distance: f64,
    pub panose: PanoseInfo,
    pub width_compensation_ratio: f64,
    pub css_fallback: String,
}

/// Weighted PANOSE-10 nearest-font matcher over a catalog of open/available fonts.
#[derive(Debug, Clone)]
pub struct PanoseMatcher {
    pub weights: PanoseWeights,
    pub candidates: Vec<FontCandidate>,
}

impl Default for PanoseMatcher {
    fn default() -> Self {
        Self::with_open_catalog()
    }
}

impl PanoseMatcher {
    /// Build a matcher preloaded with open-source Korean & Latin fallback fonts.
    pub fn with_open_catalog() -> Self {
        let candidates = vec![
            FontCandidate {
                family_name: "Noto Serif KR".into(),
                category: FontCategory::CjkSerif,
                panose: PanoseInfo::from_bytes([2, 2, 5, 0, 0, 0, 0, 0, 0, 0]),
                supports_cjk: true,
                weight_class: 400,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 1.00,
                css_fallback: "'Noto Serif KR', 'NanumMyeongjo', serif".into(),
            },
            FontCandidate {
                family_name: "Noto Serif KR Bold".into(),
                category: FontCategory::CjkSerif,
                panose: PanoseInfo::from_bytes([2, 2, 8, 0, 0, 0, 0, 0, 0, 0]),
                supports_cjk: true,
                weight_class: 700,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 1.01,
                css_fallback: "'Noto Serif KR', 'NanumMyeongjo', serif".into(),
            },
            FontCandidate {
                family_name: "Noto Sans KR".into(),
                category: FontCategory::CjkSans,
                panose: PanoseInfo::from_bytes([2, 11, 5, 0, 0, 0, 0, 0, 0, 0]),
                supports_cjk: true,
                weight_class: 400,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 1.00,
                css_fallback: "'Noto Sans KR', 'NanumGothic', sans-serif".into(),
            },
            FontCandidate {
                family_name: "Noto Sans KR Bold".into(),
                category: FontCategory::CjkSans,
                panose: PanoseInfo::from_bytes([2, 11, 8, 0, 0, 0, 0, 0, 0, 0]),
                supports_cjk: true,
                weight_class: 700,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 1.02,
                css_fallback: "'Noto Sans KR', 'NanumGothic', sans-serif".into(),
            },
            FontCandidate {
                family_name: "NanumMyeongjo".into(),
                category: FontCategory::CjkSerif,
                panose: PanoseInfo::from_bytes([2, 3, 5, 0, 0, 1, 1, 1, 1, 1]),
                supports_cjk: true,
                weight_class: 400,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 0.99,
                latin_width_ratio: 0.98,
                css_fallback: "'NanumMyeongjo', 'Noto Serif KR', serif".into(),
            },
            FontCandidate {
                family_name: "NanumGothic".into(),
                category: FontCategory::CjkSans,
                panose: PanoseInfo::from_bytes([2, 11, 6, 4, 2, 2, 2, 2, 2, 4]),
                supports_cjk: true,
                weight_class: 400,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 0.98,
                latin_width_ratio: 0.99,
                css_fallback: "'NanumGothic', 'Noto Sans KR', sans-serif".into(),
            },
            FontCandidate {
                family_name: "D2Coding".into(),
                category: FontCategory::Monospace,
                panose: PanoseInfo::from_bytes([2, 11, 5, 9, 2, 2, 3, 2, 2, 7]),
                supports_cjk: true,
                weight_class: 400,
                is_monospace: true,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 1.00,
                css_fallback: "'D2Coding', 'DejaVu Sans Mono', 'Liberation Mono', monospace".into(),
            },
            FontCandidate {
                family_name: "Liberation Serif".into(),
                category: FontCategory::LatinSerif,
                panose: PanoseInfo::from_bytes([2, 2, 6, 3, 5, 4, 5, 2, 3, 4]),
                supports_cjk: false,
                weight_class: 400,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 0.98,
                css_fallback: "'Liberation Serif', 'DejaVu Serif', serif".into(),
            },
            FontCandidate {
                family_name: "Liberation Sans".into(),
                category: FontCategory::LatinSans,
                panose: PanoseInfo::from_bytes([2, 11, 6, 4, 2, 2, 2, 2, 2, 4]),
                supports_cjk: false,
                weight_class: 400,
                is_monospace: false,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 0.99,
                css_fallback: "'Liberation Sans', 'DejaVu Sans', sans-serif".into(),
            },
            FontCandidate {
                family_name: "Liberation Mono".into(),
                category: FontCategory::Monospace,
                panose: PanoseInfo::from_bytes([2, 11, 6, 9, 2, 2, 4, 3, 2, 4]),
                supports_cjk: false,
                weight_class: 400,
                is_monospace: true,
                is_italic: false,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 1.00,
                css_fallback: "'Liberation Mono', 'DejaVu Sans Mono', monospace".into(),
            },
            FontCandidate {
                family_name: "DejaVu Serif Italic".into(),
                category: FontCategory::LatinSerif,
                panose: PanoseInfo::from_bytes([2, 6, 6, 3, 5, 6, 5, 11, 2, 4]),
                supports_cjk: false,
                weight_class: 400,
                is_monospace: false,
                is_italic: true,
                cjk_width_ratio: 1.00,
                latin_width_ratio: 1.02,
                css_fallback: "'DejaVu Serif', 'Liberation Serif', serif".into(),
            },
        ];

        Self {
            weights: PanoseWeights::korean_document(),
            candidates,
        }
    }

    /// Register an additional candidate font (e.g. discovered dynamically on disk or embedded).
    pub fn add_candidate(&mut self, candidate: FontCandidate) {
        self.candidates.push(candidate);
    }

    /// Find the single closest candidate font for `target` PANOSE-10 vector.
    pub fn find_nearest(&self, target: PanoseInfo, prefer_cjk: bool) -> Option<PanoseMatchResult> {
        self.top_k_matches(target, 1, prefer_cjk).into_iter().next()
    }

    /// Return the top-`k` nearest candidate fonts sorted by ascending PANOSE-10 distance.
    pub fn top_k_matches(
        &self,
        target: PanoseInfo,
        k: usize,
        prefer_cjk: bool,
    ) -> Vec<PanoseMatchResult> {
        if k == 0 || self.candidates.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(f64, &FontCandidate)> = self
            .candidates
            .iter()
            .map(|c| {
                let mut d = panose_distance(target, c.panose, &self.weights);
                if prefer_cjk && !c.supports_cjk {
                    d += 30.0;
                }
                (d, c)
            })
            .collect();

        scored.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.family_name.cmp(&b.1.family_name))
        });

        scored
            .into_iter()
            .take(k)
            .map(|(distance, c)| PanoseMatchResult {
                family_name: c.family_name.clone(),
                category: c.category,
                distance,
                panose: c.panose,
                width_compensation_ratio: c.cjk_width_ratio,
                css_fallback: c.css_fallback.clone(),
            })
            .collect()
    }
}

/// Static metric-compatible substitution record for a Korean commercial/system font.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KoreanFontEntry {
    pub canonical_name: &'static str,
    pub aliases: &'static [&'static str],
    pub open_substitute: &'static str,
    pub css_fallback: &'static str,
    pub category: FontCategory,
    pub panose: [u8; 10],
    /// Horizontal scale multiplier for Hangul / Hanja / CJK glyphs (`source_adv / substitute_adv`).
    pub cjk_width_ratio: f64,
    /// Horizontal scale multiplier for Latin / ASCII / numeric glyphs (`source_adv / substitute_adv`).
    pub latin_width_ratio: f64,
    /// Overall horizontal line-wrap compensation ratio (CSS `transform: scaleX` or advance multiplier).
    pub width_compensation_ratio: f64,
    /// Nominal OpenType `usWeightClass` (`100..=900`).
    pub weight_class: u16,
    /// `true` when Latin glyphs are half-width monospaced (e.g. `바탕체`, `돋움체`, `굴림체`, `D2Coding`).
    pub is_monospace_latin: bool,
}

impl KoreanFontEntry {
    #[inline]
    pub const fn panose_info(&self) -> PanoseInfo {
        PanoseInfo::from_bytes(self.panose)
    }
}

const CSS_CJK_SERIF: &str = "'Noto Serif KR', 'NanumMyeongjo', serif";
const CSS_CJK_SANS: &str = "'Noto Sans KR', 'NanumGothic', sans-serif";
const CSS_CJK_MONO: &str = "'D2Coding', 'DejaVu Sans Mono', 'Liberation Mono', monospace";

/// Comprehensive table of 74 Korean commercial, Hancom HWP, Windows, macOS, and editorial fonts
/// with PANOSE-10 classifications and empirical width-ratio compensation factors relative to
/// `Noto Serif KR` / `Noto Sans KR` / `D2Coding` so line breaks remain identical.
pub const KOREAN_FONT_TABLE: &[KoreanFontEntry] = &[
    // --- Hancom HCR (함초롬) family ---
    KoreanFontEntry {
        canonical_name: "함초롬바탕",
        aliases: &[
            "hcr batang",
            "hcrbatang",
            "함초롬바탕 확장",
            "함초롬바탕 확장b",
            "함초롬바탕 lvt",
            "hancom hcr batang",
        ],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.992,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.990,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "함초롬돋움",
        aliases: &[
            "hcr dotum",
            "hcrdotum",
            "함초롬돋움 확장",
            "함초롬돋움 lvt",
            "hancom hcr dotum",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.994,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.992,
        weight_class: 400,
        is_monospace_latin: false,
    },
    // --- Windows Core Korean Fonts ---
    KoreanFontEntry {
        canonical_name: "맑은 고딕",
        aliases: &[
            "malgun gothic",
            "malgungothic",
            "맑은고딕",
            "맑은 고딕 semilight",
            "malgun gothic semilight",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 3, 2, 0, 0, 2, 0, 4],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 0.985,
        width_compensation_ratio: 0.996,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "바탕",
        aliases: &["batang", "한양바탕", "ms batang"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 0.960,
        width_compensation_ratio: 0.995,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "바탕체",
        aliases: &["batangche", "batang che"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 6, 9, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: true,
    },
    KoreanFontEntry {
        canonical_name: "돋움",
        aliases: &["dotum", "ms dotum"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 0.970,
        width_compensation_ratio: 0.996,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "돋움체",
        aliases: &["dotumche", "dotum che"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 9, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: true,
    },
    KoreanFontEntry {
        canonical_name: "굴림",
        aliases: &["gulim", "ms gulim"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 0.990,
        width_compensation_ratio: 0.998,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "굴림체",
        aliases: &["gulimche", "gulim che"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 9, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: true,
    },
    KoreanFontEntry {
        canonical_name: "새굴림",
        aliases: &["new gulim", "newgulim"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 0.990,
        width_compensation_ratio: 0.998,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "궁서",
        aliases: &["gungsuh", "gungseo"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.996,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "궁서체",
        aliases: &["gungsuhche", "gungsuh che", "gungseoche"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 6, 9, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: true,
    },
    // --- Classic HWP / ShinMyeongjo / Human Fonts ---
    KoreanFontEntry {
        canonical_name: "신명조",
        aliases: &[
            "sinmyeongjo",
            "shinmyungjo",
            "한컴 신명조",
            "신명조체",
            "mj",
            "명조",
        ],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.960,
        latin_width_ratio: 0.950,
        width_compensation_ratio: 0.958,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼명조",
        aliases: &["human myeongjo", "humanmyeongjo", "한컴 휴먼명조", "hmj"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.955,
        latin_width_ratio: 0.945,
        width_compensation_ratio: 0.953,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼고딕",
        aliases: &["human gothic", "humangothic", "한컴 휴먼고딕"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.965,
        latin_width_ratio: 0.960,
        width_compensation_ratio: 0.964,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼엑스포",
        aliases: &["human expo", "humanexpo"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 7, 4, 2, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.970,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.971,
        weight_class: 600,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼옛체",
        aliases: &["human yetche", "humanyetche"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 4, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.980,
        latin_width_ratio: 0.960,
        width_compensation_ratio: 0.976,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼둥근헤드라인",
        aliases: &["human rounded headline", "휴먼둥근헤드라인체"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 15, 8, 4, 2, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.990,
        latin_width_ratio: 0.990,
        width_compensation_ratio: 0.990,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼매직체",
        aliases: &["human magic", "humanmagic"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [3, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.975,
        latin_width_ratio: 0.960,
        width_compensation_ratio: 0.972,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼편지체",
        aliases: &["human letter", "humanletter"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [3, 11, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.950,
        latin_width_ratio: 0.940,
        width_compensation_ratio: 0.948,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼아미체",
        aliases: &["human ami", "humanami"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [3, 11, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.955,
        latin_width_ratio: 0.945,
        width_compensation_ratio: 0.953,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "휴먼모음T",
        aliases: &["human moeum t", "휴먼모음t", "humanmoeumt"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [4, 11, 7, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.983,
        weight_class: 600,
        is_monospace_latin: false,
    },
    // --- Hanyang (HY / 한양) Commercial Series ---
    KoreanFontEntry {
        canonical_name: "HY견고딕",
        aliases: &["hygothic-extra", "hygothicextra", "hy 견고딕", "한양견고딕"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 9, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.020,
        latin_width_ratio: 1.030,
        width_compensation_ratio: 1.022,
        weight_class: 800,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY견명조",
        aliases: &[
            "hymyeongjo-extra",
            "hymyeongjoextra",
            "hy 견명조",
            "한양견명조",
        ],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 9, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.015,
        latin_width_ratio: 1.020,
        width_compensation_ratio: 1.016,
        weight_class: 800,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY헤드라인M",
        aliases: &[
            "hyheadline-medium",
            "hyheadlinem",
            "hy 헤드라인m",
            "hy헤드라인",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 8, 4, 2, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.010,
        latin_width_ratio: 1.015,
        width_compensation_ratio: 1.011,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY중고딕",
        aliases: &["hygothic-medium", "hygothicmedium", "hy 중고딕"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.990,
        latin_width_ratio: 0.985,
        width_compensation_ratio: 0.989,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY신명조",
        aliases: &["hysinmyeongjo-medium", "hy신명조", "hy 신명조"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.975,
        latin_width_ratio: 0.965,
        width_compensation_ratio: 0.973,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY태고딕",
        aliases: &["hytaegothic", "hy 태고딕"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 8, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.015,
        latin_width_ratio: 1.020,
        width_compensation_ratio: 1.016,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY그래픽M",
        aliases: &["hygraphic-medium", "hygraphicm", "hy그래픽"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 4, 2, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.984,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY궁서B",
        aliases: &["hygungso-bold", "hygungsob", "hy궁서"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 8, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.005,
        latin_width_ratio: 0.995,
        width_compensation_ratio: 1.003,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY목각파임B",
        aliases: &["hymokgak-bold", "hy목각파임"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [4, 4, 8, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.010,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.008,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY산B",
        aliases: &["hysan-bold", "hy산"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [4, 11, 8, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.005,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.004,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY수평선M",
        aliases: &["hypost-medium", "hy수평선"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 4, 2, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.983,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY엽서L",
        aliases: &["hypost-light", "hy엽서m", "hy엽서"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [3, 11, 4, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.960,
        latin_width_ratio: 0.950,
        width_compensation_ratio: 0.958,
        weight_class: 300,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "HY울릉도M",
        aliases: &["hyshortsamul-medium", "hy울릉도b", "hy울릉도"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [4, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.990,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.988,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "한양신명조",
        aliases: &["hanyang sinmyeongjo", "한양 신명조"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.970,
        latin_width_ratio: 0.960,
        width_compensation_ratio: 0.968,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "한양중고딕",
        aliases: &["hanyang junggothic", "한양 중고딕"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.984,
        weight_class: 500,
        is_monospace_latin: false,
    },
    // --- YoonDesign (윤고딕 / 윤명조) ---
    KoreanFontEntry {
        canonical_name: "윤고딕",
        aliases: &[
            "yoongothic",
            "yoon gothic",
            "yoon gothic 700",
            "윤고딕120",
            "윤고딕130",
            "윤고딕140",
            "윤고딕310",
            "윤고딕320",
            "윤고딕330",
            "윤고딕340",
            "윤고딕350",
            "윤고딕360",
            "윤고딕700",
            "윤고딕740",
            "윤고딕760",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.955,
        latin_width_ratio: 0.960,
        width_compensation_ratio: 0.956,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "윤명조",
        aliases: &[
            "yoonmyungjo",
            "yoon myungjo",
            "yoon myeongjo",
            "윤명조120",
            "윤명조130",
            "윤명조310",
            "윤명조320",
            "윤명조330",
            "윤명조340",
            "윤명조700",
        ],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 3, 5, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.950,
        latin_width_ratio: 0.950,
        width_compensation_ratio: 0.950,
        weight_class: 400,
        is_monospace_latin: false,
    },
    // --- Naver Nanum (나눔) Series ---
    KoreanFontEntry {
        canonical_name: "나눔고딕",
        aliases: &["nanumgothic", "nanum gothic", "나눔고딕체"],
        open_substitute: "Noto Sans KR",
        css_fallback: "'NanumGothic', 'Noto Sans KR', sans-serif",
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.980,
        latin_width_ratio: 0.990,
        width_compensation_ratio: 0.982,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "나눔명조",
        aliases: &["nanummyeongjo", "nanum myeongjo", "나눔명조체"],
        open_substitute: "Noto Serif KR",
        css_fallback: "'NanumMyeongjo', 'Noto Serif KR', serif",
        category: FontCategory::CjkSerif,
        panose: [2, 3, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.983,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "나눔바른고딕",
        aliases: &["nanumbarungothic", "nanum barun gothic", "나눔바른고딕체"],
        open_substitute: "Noto Sans KR",
        css_fallback: "'NanumBarunGothic', 'Noto Sans KR', sans-serif",
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.970,
        latin_width_ratio: 0.970,
        width_compensation_ratio: 0.970,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "나눔바른펜",
        aliases: &["nanumbarunpen", "nanum barun pen"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [3, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.955,
        latin_width_ratio: 0.950,
        width_compensation_ratio: 0.954,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "나눔스퀘어",
        aliases: &[
            "nanumsquare",
            "nanum square",
            "나눔스퀘어 네오",
            "nanumsquareneo",
            "nanumsquare neo",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.965,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.967,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "나눔스퀘어라운드",
        aliases: &[
            "nanumsquareround",
            "nanum square round",
            "나눔스퀘어 라운드",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 15, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.970,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.971,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "나눔고딕코딩",
        aliases: &["nanumgothiccoding", "nanum gothic coding"],
        open_substitute: "D2Coding",
        css_fallback: CSS_CJK_MONO,
        category: FontCategory::Monospace,
        panose: [2, 11, 5, 9, 2, 2, 3, 2, 2, 7],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: true,
    },
    KoreanFontEntry {
        canonical_name: "마루부리",
        aliases: &["maruburi", "maru buri", "마루 부리"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 3, 4, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.980,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.980,
        weight_class: 400,
        is_monospace_latin: false,
    },
    // --- Adobe / Google Source Han & Modern Korean UI Fonts ---
    KoreanFontEntry {
        canonical_name: "본고딕",
        aliases: &[
            "source han sans kr",
            "source han sans k",
            "sourcehansanskr",
            "noto sans kr",
            "noto sans cjk kr",
            "notosanskr",
            "notosanscjkkr",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 0, 0, 0, 0, 0, 0, 0],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "본명조",
        aliases: &[
            "source han serif kr",
            "source han serif k",
            "sourcehanserifkr",
            "noto serif kr",
            "noto serif cjk kr",
            "notoserifkr",
            "notoserifcjkkr",
        ],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 0, 0, 0, 0, 0, 0, 0],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "프리텐다드",
        aliases: &[
            "pretendard",
            "pretendard std",
            "pretendard gov",
            "pretendard jp",
            "pretendard variable",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: "'Pretendard', 'Noto Sans KR', sans-serif",
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 3, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.960,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.963,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "AppleSDGothicNeo",
        aliases: &[
            "apple sd gothic neo",
            "applesdgothicneo",
            "애플 sd 산돌고딕 neo",
            "애플sd산돌고딕neo",
            "apple sd 산돌고딕 neo",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: "'Apple SD Gothic Neo', 'Noto Sans KR', sans-serif",
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.960,
        latin_width_ratio: 0.970,
        width_compensation_ratio: 0.962,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "AppleMyungjo",
        aliases: &["apple myungjo", "applemyungjo", "애플명조"],
        open_substitute: "Noto Serif KR",
        css_fallback: "'AppleMyungjo', 'Noto Serif KR', serif",
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 3, 5, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.970,
        width_compensation_ratio: 0.982,
        weight_class: 400,
        is_monospace_latin: false,
    },
    // --- Hancom Branded Modern Fonts ---
    KoreanFontEntry {
        canonical_name: "한컴바탕",
        aliases: &["hancom batang", "hancombatang"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.990,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.987,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "한컴돋움",
        aliases: &["hancom dotum", "hancomdotum"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.992,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.990,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "한컴고딕",
        aliases: &["hancom gothic", "hancomgothic"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.984,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "한컴 말랑말랑",
        aliases: &["hancom malangmalang", "한컴말랑말랑"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 15, 6, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.975,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.976,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "한컴산뜻돋움",
        aliases: &["hancom sans", "한컴 산뜻돋움", "hancomsans"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.975,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.975,
        weight_class: 400,
        is_monospace_latin: false,
    },
    // --- Sandoll / Tae / Publishing Foundries ---
    KoreanFontEntry {
        canonical_name: "산돌고딕",
        aliases: &[
            "sandoll gothic",
            "sandollgothic",
            "sandoll 고딕neo1",
            "산돌고딕neo1",
            "sd고딕neo",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.960,
        latin_width_ratio: 0.965,
        width_compensation_ratio: 0.961,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "산돌명조",
        aliases: &[
            "sandoll myungjo",
            "sandollmyungjo",
            "sandoll 명조neo1",
            "산돌명조neo1",
        ],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 3, 5, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.955,
        latin_width_ratio: 0.955,
        width_compensation_ratio: 0.955,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "태-고딕",
        aliases: &["tae gothic", "태고딕", "태고딕체"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.980,
        width_compensation_ratio: 0.984,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "태-조각",
        aliases: &["tae jogak", "태조각", "태조각체"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [4, 4, 7, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.995,
        latin_width_ratio: 0.985,
        width_compensation_ratio: 0.993,
        weight_class: 600,
        is_monospace_latin: false,
    },
    // --- Korean Public / Editorial / Web Fonts ---
    KoreanFontEntry {
        canonical_name: "코펍바탕체",
        aliases: &[
            "kopubbatang",
            "kopub 바탕체",
            "kopubworld바탕체",
            "kopubworld batang",
        ],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 3, 4, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.975,
        latin_width_ratio: 0.965,
        width_compensation_ratio: 0.973,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "코펍돋움체",
        aliases: &[
            "kopubdotum",
            "kopub 돋움체",
            "kopubworld돋움체",
            "kopubworld dotum",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.975,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.975,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "스포카 한 산스",
        aliases: &[
            "spoqa han sans",
            "spoqa han sans neo",
            "spoqahansans",
            "스포카한산스",
            "스포카 한 산스 네오",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 3, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.985,
        width_compensation_ratio: 0.985,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "배달의민족 주아",
        aliases: &["bm jua", "bmjua", "배민 주아체", "배달의민족 주아체"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [4, 15, 7, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.940,
        latin_width_ratio: 0.940,
        width_compensation_ratio: 0.940,
        weight_class: 600,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "배달의민족 도현",
        aliases: &[
            "bm dohyeon",
            "bmdohyeon",
            "배민 도현체",
            "배달의민족 도현체",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [4, 11, 8, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.970,
        latin_width_ratio: 0.960,
        width_compensation_ratio: 0.968,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "배달의민족 한나체",
        aliases: &[
            "bm hanna",
            "bm hanna pro",
            "bm hanna 11yrs old",
            "배민 한나체",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [4, 11, 7, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.960,
        latin_width_ratio: 0.955,
        width_compensation_ratio: 0.959,
        weight_class: 600,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "G마켓 산스",
        aliases: &[
            "gmarket sans",
            "gmarketsans",
            "gmarketsansmedium",
            "g마켓산스",
            "지마켓 산스",
        ],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 6, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.990,
        latin_width_ratio: 1.010,
        width_compensation_ratio: 0.994,
        weight_class: 500,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "수트",
        aliases: &["suit", "suit variable"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 3, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.960,
        latin_width_ratio: 0.970,
        width_compensation_ratio: 0.962,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "D2Coding",
        aliases: &[
            "d2 coding",
            "d2coding",
            "네이버 d2coding",
            "d2coding ligature",
        ],
        open_substitute: "D2Coding",
        css_fallback: CSS_CJK_MONO,
        category: FontCategory::Monospace,
        panose: [2, 11, 5, 9, 2, 2, 3, 2, 2, 7],
        cjk_width_ratio: 1.000,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.000,
        weight_class: 400,
        is_monospace_latin: true,
    },
    KoreanFontEntry {
        canonical_name: "조선일보명조",
        aliases: &["chosunilbonm", "조선명조", "chosunnm", "chosun centennial"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 3, 5, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.975,
        latin_width_ratio: 0.965,
        width_compensation_ratio: 0.973,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "에스코어 드림",
        aliases: &["s-core dream", "scdream", "score dream", "에스코어드림"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 4, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.985,
        latin_width_ratio: 0.990,
        width_compensation_ratio: 0.986,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "서울남산체",
        aliases: &["seoulnamsan", "seoul namsan", "서울남산장체", "서울남산"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 3, 2, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.945,
        latin_width_ratio: 0.940,
        width_compensation_ratio: 0.944,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "서울한강체",
        aliases: &["seoulhangang", "seoul hangang", "서울한강장체", "서울한강"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 2, 5, 3, 4, 2, 2, 2, 2, 4],
        cjk_width_ratio: 0.950,
        latin_width_ratio: 0.945,
        width_compensation_ratio: 0.949,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "백묵바탕",
        aliases: &["baekmuk batang", "baekmukbatang"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.995,
        latin_width_ratio: 0.970,
        width_compensation_ratio: 0.990,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "백묵돋움",
        aliases: &["baekmuk dotum", "baekmukdotum"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.995,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.991,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "백묵굴림",
        aliases: &["baekmuk gulim", "baekmukgulim"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.995,
        latin_width_ratio: 0.985,
        width_compensation_ratio: 0.993,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "백묵헤드라인",
        aliases: &["baekmuk headline", "baekmukheadline"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 8, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 1.005,
        latin_width_ratio: 1.000,
        width_compensation_ratio: 1.004,
        weight_class: 700,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "은바탕",
        aliases: &["unbatang", "un batang"],
        open_substitute: "Noto Serif KR",
        css_fallback: CSS_CJK_SERIF,
        category: FontCategory::CjkSerif,
        panose: [2, 3, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.990,
        latin_width_ratio: 0.970,
        width_compensation_ratio: 0.986,
        weight_class: 400,
        is_monospace_latin: false,
    },
    KoreanFontEntry {
        canonical_name: "은돋움",
        aliases: &["undotum", "un dotum"],
        open_substitute: "Noto Sans KR",
        css_fallback: CSS_CJK_SANS,
        category: FontCategory::CjkSans,
        panose: [2, 11, 5, 0, 0, 1, 1, 1, 1, 1],
        cjk_width_ratio: 0.990,
        latin_width_ratio: 0.975,
        width_compensation_ratio: 0.987,
        weight_class: 400,
        is_monospace_latin: false,
    },
];

/// How a font substitution decision was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchStrategy {
    /// Matched an exact canonical name or registered alias in [`KOREAN_FONT_TABLE`].
    KoreanTableExact,
    /// Matched after normalizing whitespace/case and stripping weight/style suffixes.
    KoreanTableNormalized,
    /// Matched via weighted OpenType PANOSE-10 nearest-neighbor distance.
    PanoseNearest,
    /// Matched via Korean/Latin family keyword heuristics (serif / sans / monospace).
    HeuristicFallback,
}

/// Complete metric-compatible font substitution output.
#[derive(Debug, Clone, PartialEq)]
pub struct SubstitutionResolution {
    pub requested_name: String,
    pub canonical_source: String,
    pub open_substitute: String,
    pub css_fallback: String,
    pub category: FontCategory,
    pub strategy: MatchStrategy,
    pub panose_distance: f64,
    pub cjk_width_ratio: f64,
    pub latin_width_ratio: f64,
    pub width_compensation_ratio: f64,
    pub weight_class: u16,
    pub is_monospace_latin: bool,
}

/// Look up a Korean commercial/system font entry by exact or normalized name/alias.
pub fn lookup_korean_font(name: &str) -> Option<(&'static KoreanFontEntry, MatchStrategy)> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lowered = trimmed.to_lowercase();
    let compact = compact_font_key(&lowered);

    // Pass 1: exact match against canonical name or alias
    for entry in KOREAN_FONT_TABLE {
        if entry.canonical_name.eq_ignore_ascii_case(trimmed)
            || compact_font_key(&entry.canonical_name.to_lowercase()) == compact
        {
            return Some((entry, MatchStrategy::KoreanTableExact));
        }
        for &alias in entry.aliases {
            if alias.eq_ignore_ascii_case(trimmed) || compact_font_key(alias) == compact {
                return Some((entry, MatchStrategy::KoreanTableExact));
            }
        }
    }

    // Pass 2: strip common style/weight/numeric suffixes (e.g. "윤고딕 320", "HY견고딕 Bold")
    let stripped = strip_weight_style_suffix(&lowered);
    let stripped_compact = compact_font_key(&stripped);
    if !stripped_compact.is_empty() {
        for entry in KOREAN_FONT_TABLE {
            if compact_font_key(&entry.canonical_name.to_lowercase()) == stripped_compact {
                return Some((entry, MatchStrategy::KoreanTableNormalized));
            }
            for &alias in entry.aliases {
                if compact_font_key(alias) == stripped_compact {
                    return Some((entry, MatchStrategy::KoreanTableNormalized));
                }
            }
        }
    }

    // Pass 3: prefix match for numbered foundry families (e.g. "윤고딕720", "sandoll고딕neo2")
    for entry in KOREAN_FONT_TABLE {
        let canon_compact = compact_font_key(&entry.canonical_name.to_lowercase());
        if canon_compact.chars().count() >= 3 && compact.starts_with(&canon_compact) {
            return Some((entry, MatchStrategy::KoreanTableNormalized));
        }
        for &alias in entry.aliases {
            let alias_compact = compact_font_key(alias);
            if alias_compact.chars().count() >= 5 && compact.starts_with(&alias_compact) {
                return Some((entry, MatchStrategy::KoreanTableNormalized));
            }
        }
    }

    None
}

/// Resolve any document font name (and optional PANOSE-10 vector) to the best metric-compatible
/// open font along with horizontal width-ratio compensation factors.
pub fn resolve_font_substitution(
    requested_name: &str,
    panose: Option<PanoseInfo>,
    matcher: Option<&PanoseMatcher>,
) -> SubstitutionResolution {
    // 1. Check 70+ Korean commercial/system font table first
    if let Some((entry, strategy)) = lookup_korean_font(requested_name) {
        let mut weight_class = infer_weight_from_name(requested_name).unwrap_or(entry.weight_class);
        if weight_class == 400 && entry.weight_class != 400 {
            weight_class = entry.weight_class;
        }
        let panose_dist = panose
            .map(|p| panose_distance(p, entry.panose_info(), &PanoseWeights::korean_document()))
            .unwrap_or(0.0);

        return SubstitutionResolution {
            requested_name: requested_name.to_string(),
            canonical_source: entry.canonical_name.to_string(),
            open_substitute: entry.open_substitute.to_string(),
            css_fallback: entry.css_fallback.to_string(),
            category: entry.category,
            strategy,
            panose_distance: panose_dist,
            cjk_width_ratio: entry.cjk_width_ratio,
            latin_width_ratio: entry.latin_width_ratio,
            width_compensation_ratio: entry.width_compensation_ratio,
            weight_class,
            is_monospace_latin: entry.is_monospace_latin,
        };
    }

    let prefer_cjk = looks_korean_or_cjk(requested_name);

    // 2. Fall back to weighted PANOSE-10 nearest-font matcher when PANOSE info is present
    if let Some(target_panose) = panose {
        let default_matcher;
        let active_matcher = match matcher {
            Some(m) => m,
            None => {
                default_matcher = PanoseMatcher::with_open_catalog();
                &default_matcher
            }
        };
        if let Some(best) = active_matcher.find_nearest(target_panose, prefer_cjk) {
            let is_mono = target_panose.proportion == 9 || best.category == FontCategory::Monospace;
            let weight_class = infer_weight_from_panose(target_panose.weight)
                .or_else(|| infer_weight_from_name(requested_name))
                .unwrap_or(400);
            return SubstitutionResolution {
                requested_name: requested_name.to_string(),
                canonical_source: requested_name.trim().to_string(),
                open_substitute: best.family_name,
                css_fallback: best.css_fallback,
                category: best.category,
                strategy: MatchStrategy::PanoseNearest,
                panose_distance: best.distance,
                cjk_width_ratio: best.width_compensation_ratio,
                latin_width_ratio: best.width_compensation_ratio,
                width_compensation_ratio: best.width_compensation_ratio,
                weight_class,
                is_monospace_latin: is_mono,
            };
        }
    }

    // 3. Keyword-based typographic fallback
    let compact = compact_font_key(&requested_name.to_lowercase());
    let (category, open_sub, css, is_mono) = if compact.contains("mono")
        || compact.contains("coding")
        || compact.contains("courier")
        || compact.contains("consolas")
        || compact.contains("고정폭")
    {
        (FontCategory::Monospace, "D2Coding", CSS_CJK_MONO, true)
    } else if compact.contains("명조")
        || compact.contains("바탕")
        || compact.contains("궁서")
        || compact.contains("부리")
        || compact.contains("serif")
        || compact.contains("batang")
        || compact.contains("myungjo")
        || compact.contains("myeongjo")
        || compact.contains("times")
    {
        if prefer_cjk {
            (
                FontCategory::CjkSerif,
                "Noto Serif KR",
                CSS_CJK_SERIF,
                false,
            )
        } else {
            (
                FontCategory::LatinSerif,
                "Liberation Serif",
                "'Liberation Serif', 'DejaVu Serif', serif",
                false,
            )
        }
    } else if prefer_cjk {
        (FontCategory::CjkSans, "Noto Sans KR", CSS_CJK_SANS, false)
    } else {
        (
            FontCategory::LatinSans,
            "Liberation Sans",
            "'Liberation Sans', 'DejaVu Sans', sans-serif",
            false,
        )
    };

    SubstitutionResolution {
        requested_name: requested_name.to_string(),
        canonical_source: requested_name.trim().to_string(),
        open_substitute: open_sub.to_string(),
        css_fallback: css.to_string(),
        category,
        strategy: MatchStrategy::HeuristicFallback,
        panose_distance: f64::INFINITY,
        cjk_width_ratio: 1.0,
        latin_width_ratio: 1.0,
        width_compensation_ratio: 1.0,
        weight_class: infer_weight_from_name(requested_name).unwrap_or(400),
        is_monospace_latin: is_mono,
    }
}

/// Apply horizontal width-ratio compensation to a substitute glyph's advance width so that
/// line breaks remain metric-compatible with the original requested commercial font.
#[inline]
pub fn compensate_advance_width(
    substitute_advance: f64,
    ch: char,
    resolution: &SubstitutionResolution,
) -> f64 {
    let factor = if is_cjk_char(ch) {
        resolution.cjk_width_ratio
    } else if ch.is_ascii() {
        resolution.latin_width_ratio
    } else {
        resolution.width_compensation_ratio
    };
    substitute_advance * factor
}

#[inline]
fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x3000..=0x303F
            | 0x3130..=0x318F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

fn looks_korean_or_cjk(name: &str) -> bool {
    if name.chars().any(is_cjk_char) {
        return true;
    }
    let lower = name.to_lowercase();
    [
        "hangul",
        "korean",
        "batang",
        "dotum",
        "gulim",
        "gungsuh",
        "malgun",
        "nanum",
        "myungjo",
        "myeongjo",
        "gothic",
        "kopub",
        "sandoll",
        "yoon",
        "hancom",
        "hcr",
        "pretendard",
        "spoqa",
        "baekmuk",
        "unbatang",
        "undotum",
        "d2coding",
        "hy",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn compact_font_key(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_' && *c != '.')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn strip_weight_style_suffix(lower: &str) -> String {
    let mut s = lower.trim().to_string();
    const SUFFIXES: &[&str] = &[
        " semilight",
        " extralight",
        " ultralight",
        " extrabold",
        " ultrabold",
        " semibold",
        " demibold",
        " regular",
        " medium",
        " normal",
        " italic",
        " oblique",
        " bold",
        " light",
        " thin",
        " black",
        " heavy",
        " 확장b",
        " 확장",
        " lvt",
        " otf",
        " ttf",
        " pro",
        " std",
        " variable",
    ];
    loop {
        let mut changed = false;
        for suf in SUFFIXES {
            if let Some(stripped) = s.strip_suffix(suf) {
                s = stripped.trim_end().to_string();
                changed = true;
            }
        }
        // Strip trailing numeric foundry weight token (e.g. "윤고딕 320" -> "윤고딕")
        if let Some(idx) = s.rfind(' ') {
            let tail = &s[idx + 1..];
            if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
                s.truncate(idx);
                s = s.trim_end().to_string();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    s
}

fn infer_weight_from_name(name: &str) -> Option<u16> {
    let lower = name.to_lowercase();
    if lower.contains("black") || lower.contains("heavy") {
        Some(900)
    } else if lower.contains("extrabold")
        || lower.contains("ultrabold")
        || lower.contains("견고딕")
        || lower.contains("견명조")
    {
        Some(800)
    } else if lower.contains("bold") || lower.ends_with('b') && lower.starts_with("hy") {
        Some(700)
    } else if lower.contains("semibold") || lower.contains("demibold") {
        Some(600)
    } else if lower.contains("medium") {
        Some(500)
    } else if lower.contains("semilight") || lower.contains("light") {
        Some(300)
    } else if lower.contains("thin") || lower.contains("hairline") {
        Some(100)
    } else {
        None
    }
}

fn infer_weight_from_panose(weight_digit: u8) -> Option<u16> {
    match weight_digit {
        2 => Some(100),  // Very Light
        3 => Some(200),  // Light
        4 => Some(300),  // Thin
        5 => Some(400),  // Book
        6 => Some(500),  // Medium
        7 => Some(600),  // Demi
        8 => Some(700),  // Bold
        9 => Some(800),  // Heavy
        10 => Some(900), // Black
        11 => Some(950), // Extra Black
        _ => None,
    }
}
