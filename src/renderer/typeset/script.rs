//! 7-Script Font Dispatch, Metric Resolution, Grapheme/Old-Hangul Clustering,
//! Auto-Spacing, and Condense Compression (Spec §1.1, §1.2, §1.6).

use crate::model::{CharShape, DocInfo, DocInfoExt, FontFace, ParaShape, ScriptGroup};
use crate::renderer::font_env::{
    FontCategory, FontEnvironment, OpenTypeFontMetrics, SyntheticFontStyle,
};
use crate::renderer::font_metrics::{
    is_hancom_pua_char, is_old_hangul_choseong, is_old_hangul_combining_jamo,
    is_old_hangul_jongseong, is_old_hangul_jungseong, is_pua_char, measure_font_space_advance_px,
    measure_glyph_advance_for_category_px, measure_kerning_for_category_px,
    try_compose_hangul_jamo,
};
use crate::units::HwpUnit;

/// Convert `HwpUnit` (`1 pt = 100 HWPUNIT`) to CSS px at 96 DPI (`1 pt = 4/3 px`).
#[inline]
pub fn hwp_to_px(unit: HwpUnit) -> f64 {
    f64::from(unit.raw()) * (96.0 / 7200.0)
}

/// Convert typographic points to CSS px at 96 DPI.
#[inline]
pub fn pt_to_px(pt: f64) -> f64 {
    pt * (96.0 / 72.0)
}

/// Classification of a segmented grapheme cluster for shaping and line-breaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClusterKind {
    Normal,
    OldHangulJamo,
    HancomPua,
    Whitespace,
    NonBreakingSpace,
    SoftHyphen,
    HardLineBreak,
    Tab,
    InlineObject,
}

/// Raw segmented grapheme cluster before metric shaping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphemeCluster {
    /// Original UTF-8 slice for this cluster.
    pub text: String,
    /// Losslessly NFC-composed modern Hangul syllable if the cluster is a modern Jamo sequence.
    pub nfc_composed: Option<char>,
    /// Logical char offset within the source string.
    pub char_offset: usize,
    /// Number of Unicode scalar values in `text`.
    pub char_len: usize,
    /// Resolved Hancom 7-script slot.
    pub script: ScriptGroup,
    pub kind: ClusterKind,
}

/// Fully resolved typographic parameters for a single Hancom script slot.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedScriptStyle {
    pub script: ScriptGroup,
    pub font_id: u16,
    pub font_name: String,
    pub font_family_css: String,
    pub category: FontCategory,
    pub base_size_px: f64,
    pub effective_size_px: f64,
    /// Horizontal scaling factor in `[0.50, 2.00]`.
    pub ratio: f64,
    /// Character spacing percentage in `[-50, 50]`.
    pub spacing_percent: i16,
    /// Relative size percentage in `[10, 250]`.
    pub rel_size_percent: u8,
    /// Vertical offset percentage in `[-100, 100]`.
    pub char_offset_percent: i8,
    /// Net baseline shift in CSS px (negative = raised upward in Y-down coordinates).
    pub baseline_shift_px: f64,
    pub use_kerning: bool,
    pub use_font_space: bool,
    pub bold: bool,
    pub italic: bool,
    pub synthetic: SyntheticFontStyle,
    pub metrics: OpenTypeFontMetrics,
}

/// A shaped cluster carrying exact per-glyph advance, kerning, tracking, auto-spacing,
/// and justification expansion fields.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedCluster {
    pub text: String,
    pub original_text: String,
    pub logical_start: usize,
    pub char_len: usize,
    pub script: ScriptGroup,
    pub kind: ClusterKind,
    pub char_shape_id: u16,
    pub style: ResolvedScriptStyle,
    /// Base glyph advance scaled by horizontal `ratio` (px).
    pub glyph_advance_px: f64,
    /// Pairwise OpenType kerning applied BEFORE this cluster (px).
    pub kerning_px: f64,
    /// Inter-character tracking (`spacing`) applied AFTER this cluster (px).
    pub tracking_px: f64,
    /// Inter-script micro-gap (`auto_space_ea_en` / `auto_space_ea_num`, ~1/6 em) BEFORE this cluster (px).
    pub auto_space_before_px: f64,
    /// Additional horizontal expansion assigned during justification/distribution (px).
    pub extra_justify_px: f64,
    /// Compression delta (<= 0.0) applied by `ParaShape.condense` (px).
    pub condense_delta_px: f64,
    /// Optional explicit ascent/descent override for inline controls (Ruby, CharOverlap, etc.).
    pub inline_ascent_px: Option<f64>,
    pub inline_descent_px: Option<f64>,
}

impl ShapedCluster {
    /// Total horizontal advance occupied by this cluster including kerning, auto-space,
    /// tracking, justification expansion, and condense adjustment.
    #[inline]
    pub fn total_advance_px(&self) -> f64 {
        (self.kerning_px
            + self.auto_space_before_px
            + self.glyph_advance_px
            + self.tracking_px
            + self.extra_justify_px
            + self.condense_delta_px)
            .max(0.0)
    }

    /// Natural advance before justification or condense adjustments.
    #[inline]
    pub fn natural_advance_px(&self) -> f64 {
        (self.kerning_px + self.auto_space_before_px + self.glyph_advance_px + self.tracking_px)
            .max(0.0)
    }

    #[inline]
    pub fn is_whitespace(&self) -> bool {
        self.kind == ClusterKind::Whitespace
    }

    #[inline]
    pub fn is_break_space(&self) -> bool {
        self.kind == ClusterKind::Whitespace
    }

    #[inline]
    pub fn is_hard_break(&self) -> bool {
        self.kind == ClusterKind::HardLineBreak
    }

    #[inline]
    pub fn is_soft_hyphen(&self) -> bool {
        self.kind == ClusterKind::SoftHyphen
    }

    #[inline]
    pub fn is_tab(&self) -> bool {
        self.kind == ClusterKind::Tab
    }

    #[inline]
    pub fn primary_char(&self) -> Option<char> {
        self.text.chars().next()
    }

    #[inline]
    pub fn ascent_px(&self) -> f64 {
        self.inline_ascent_px.unwrap_or_else(|| {
            self.style
                .metrics
                .baseline_offset_px(self.style.effective_size_px)
        })
    }

    #[inline]
    pub fn descent_px(&self) -> f64 {
        self.inline_descent_px.unwrap_or_else(|| {
            let desc = (-self.style.metrics.descender_ratio).clamp(0.10, 0.35);
            self.style.effective_size_px * desc
        })
    }
}

/// Returns `true` if `ch` is a Unicode non-spacing or enclosing combining mark or variation selector
/// that attaches to its preceding base scalar value.
#[inline]
pub fn is_combining_mark(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F      // Combining Diacritical Marks
            | 0x0483..=0x0489 // Cyrillic combining
            | 0x0591..=0x05BD // Hebrew points
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A // Arabic marks
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x1AB0..=0x1AFF // Combining Diacritical Marks Extended
            | 0x1DC0..=0x1DFF // Combining Diacritical Marks Supplement
            | 0x20D0..=0x20FF // Combining Diacritical Marks for Symbols
            | 0x302A..=0x302F // Ideographic Tone Marks / Hangul tone marks
            | 0x3099..=0x309A // Kana voiced sound marks
            | 0xFE00..=0xFE0F // Variation Selectors
            | 0xFE20..=0xFE2F // Combining Half Marks
            | 0xE0100..=0xE01EF // Variation Selectors Supplement
    )
}

/// Returns `true` if `ch` belongs to an East Asian script (Hangul, Hanja, Japanese) for auto-spacing.
#[inline]
pub fn is_east_asian_char(ch: char) -> bool {
    matches!(
        ScriptGroup::classify_char(ch),
        ScriptGroup::Hangul | ScriptGroup::Hanja | ScriptGroup::Japanese
    )
}

/// Returns `true` if `ch` is a Latin alphabetic letter for `auto_space_ea_en`.
#[inline]
pub fn is_latin_letter(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || matches!(ch as u32, 0x00C0..=0x00D6 | 0x00D8..=0x00F6 | 0x00F8..=0x024F | 0x1E00..=0x1EFF)
}

/// Returns `true` if `ch` is an ASCII digit (`'0'..='9'`) for `auto_space_ea_num`.
#[inline]
pub fn is_ascii_digit_char(ch: char) -> bool {
    ch.is_ascii_digit()
}

/// Compute Hancom inter-script micro-gap (`1/6 em`) between `prev` and `next`
/// honoring `ParaShape.auto_space_ea_en` and `ParaShape.auto_space_ea_num`.
#[inline]
pub fn compute_auto_space_gap_px(
    prev: char,
    next: char,
    para_shape: &ParaShape,
    font_size_px: f64,
) -> f64 {
    if prev.is_whitespace() || next.is_whitespace() || prev.is_control() || next.is_control() {
        return 0.0;
    }
    let gap = font_size_px / 6.0;
    if para_shape.auto_space_ea_en
        && ((is_east_asian_char(prev) && is_latin_letter(next))
            || (is_latin_letter(prev) && is_east_asian_char(next)))
    {
        return gap;
    }
    if para_shape.auto_space_ea_num
        && ((is_east_asian_char(prev) && is_ascii_digit_char(next))
            || (is_ascii_digit_char(prev) && is_east_asian_char(next)))
    {
        return gap;
    }
    0.0
}

/// Resolve the `FontFace` for `(char_shape, script)` using `DocInfoExt.fonts_by_script` when present
/// and falling back to flat `DocInfo.fonts`.
pub fn lookup_font_face<'a>(
    doc_info: &'a DocInfo,
    doc_info_ext: Option<&'a DocInfoExt>,
    char_shape: &CharShape,
    script: ScriptGroup,
) -> Option<&'a FontFace> {
    let font_id = char_shape.font_id_for_script(script);
    if let Some(ext) = doc_info_ext
        && let Some(face) = ext.fonts_by_script.get(script, font_id)
    {
        return Some(face);
    }
    doc_info
        .fonts
        .iter()
        .find(|f| f.id == font_id)
        .or_else(|| doc_info.fonts.get(font_id as usize))
}

/// Resolve full per-script metrics, scaling, offset, font face, and synthetic flags for `script`.
pub fn resolve_script_style(
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
    font_env: &FontEnvironment,
    char_shape: &CharShape,
    script: ScriptGroup,
) -> ResolvedScriptStyle {
    let font_id = char_shape.font_id_for_script(script);
    let face_opt = lookup_font_face(doc_info, doc_info_ext, char_shape, script);

    let resolved = match face_opt {
        Some(face) => font_env.resolve_face_for_script(face, script, char_shape.bold),
        None => font_env.resolve_for_script(doc_info.font_name(font_id), script, char_shape.bold),
    };

    let font_name = face_opt
        .map(|f| f.name.clone())
        .unwrap_or_else(|| resolved.canonical_alias.to_string());

    // Per-script ratio (clamped 50..=200%), falling back to legacy `ratio_percent` if per-script slot is default 100.
    let slot_ratio = char_shape.ratio_for_script(script);
    let raw_ratio_pct = if slot_ratio == 100 && char_shape.ratio_percent != 100 {
        char_shape.ratio_percent
    } else {
        u16::from(slot_ratio)
    };
    let ratio = (f64::from(raw_ratio_pct.clamp(50, 200))) / 100.0;

    // Per-script spacing (-50..=50%), falling back to legacy `spacing_percent` if per-script slot is 0.
    let slot_spacing = char_shape.spacing_for_script(script);
    let spacing_percent = if slot_spacing == 0 && char_shape.spacing_percent != 0 {
        char_shape.spacing_percent.clamp(-50, 50)
    } else {
        i16::from(slot_spacing.clamp(-50, 50))
    };

    // Per-script relative size (10..=250%).
    let rel_size_percent = char_shape.rel_size_for_script(script).clamp(10, 250);
    let base_size_px = hwp_to_px(char_shape.base_size).max(1.0);
    let sub_sup_scale = if char_shape.superscript || char_shape.subscript {
        0.58
    } else {
        1.0
    };
    let effective_size_px = base_size_px * (f64::from(rel_size_percent) / 100.0) * sub_sup_scale;

    // Per-script vertical offset (-100..=100%): positive raises text (negative Y in Y-down CSS).
    let char_offset_percent = char_shape.offset_for_script(script).clamp(-100, 100);
    let mut baseline_shift_px = -effective_size_px * (f64::from(char_offset_percent) / 100.0);
    if char_shape.superscript {
        baseline_shift_px -= base_size_px * 0.38;
    } else if char_shape.subscript {
        baseline_shift_px += base_size_px * 0.18;
    }

    let synthetic = font_env.synthetic_style(resolved.category, char_shape.bold, char_shape.italic);

    ResolvedScriptStyle {
        script,
        font_id,
        font_name,
        font_family_css: resolved.css_stack.to_string(),
        category: resolved.category,
        base_size_px,
        effective_size_px,
        ratio,
        spacing_percent,
        rel_size_percent,
        char_offset_percent,
        baseline_shift_px,
        use_kerning: char_shape.use_kerning,
        use_font_space: char_shape.use_font_space,
        bold: char_shape.bold,
        italic: char_shape.italic,
        synthetic,
        metrics: resolved.metrics,
    }
}

/// Segment text into Extended Grapheme Clusters with specialized handling for:
/// - Old Hangul Conjoining Jamo (`L+ V+ T*` across `U+1100..=U+11FF`, `U+A960..=U+A97F`, `U+D7B0..=U+D7FF`)
/// - Hancom PUA (`U+E0BC..=U+F8F7`)
/// - Combining diacritical marks, variation selectors, and ZWJ sequences
/// - Control codes (Tab, LineBreak, Soft Hyphen `U+00AD` / HWP `U+0018`, NBSP `U+00A0` / HWP `U+001E`).
pub fn segment_grapheme_clusters(text: &str, base_char_offset: usize) -> Vec<GraphemeCluster> {
    let chars: Vec<char> = text.chars().collect();
    let mut clusters = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    let mut last_strong_script = ScriptGroup::Hangul;

    while i < chars.len() {
        let start = i;
        let ch = chars[i];

        // 1. Explicit control & whitespace characters
        if ch == '\n' {
            clusters.push(GraphemeCluster {
                text: "\n".to_string(),
                nfc_composed: None,
                char_offset: base_char_offset + start,
                char_len: 1,
                script: last_strong_script,
                kind: ClusterKind::HardLineBreak,
            });
            i += 1;
            continue;
        }
        if ch == '\r' {
            i += 1;
            continue;
        }
        if ch == '\t' {
            clusters.push(GraphemeCluster {
                text: "\t".to_string(),
                nfc_composed: None,
                char_offset: base_char_offset + start,
                char_len: 1,
                script: last_strong_script,
                kind: ClusterKind::Tab,
            });
            i += 1;
            continue;
        }
        if ch == '\u{00AD}' || ch == '\u{0018}' {
            clusters.push(GraphemeCluster {
                text: ch.to_string(),
                nfc_composed: None,
                char_offset: base_char_offset + start,
                char_len: 1,
                script: last_strong_script,
                kind: ClusterKind::SoftHyphen,
            });
            i += 1;
            continue;
        }
        if ch == '\u{00A0}' || ch == '\u{001E}' {
            clusters.push(GraphemeCluster {
                text: ch.to_string(),
                nfc_composed: None,
                char_offset: base_char_offset + start,
                char_len: 1,
                script: last_strong_script,
                kind: ClusterKind::NonBreakingSpace,
            });
            i += 1;
            continue;
        }
        if ch == ' ' || ch == '\u{3000}' || ch == '\u{001F}' {
            let script = if ch == '\u{3000}' {
                ScriptGroup::Symbol
            } else {
                last_strong_script
            };
            clusters.push(GraphemeCluster {
                text: ch.to_string(),
                nfc_composed: None,
                char_offset: base_char_offset + start,
                char_len: 1,
                script,
                kind: ClusterKind::Whitespace,
            });
            i += 1;
            continue;
        }

        // 2. Old Hangul Conjoining Jamo sequence: L+ V+ T* (plus any trailing Hangul tone marks)
        if is_old_hangul_choseong(ch) || is_old_hangul_jungseong(ch) || is_old_hangul_jongseong(ch)
        {
            let mut end = i + 1;
            if is_old_hangul_choseong(ch) {
                while end < chars.len() && is_old_hangul_choseong(chars[end]) {
                    end += 1;
                }
                while end < chars.len() && is_old_hangul_jungseong(chars[end]) {
                    end += 1;
                }
                while end < chars.len() && is_old_hangul_jongseong(chars[end]) {
                    end += 1;
                }
            } else if is_old_hangul_jungseong(ch) {
                while end < chars.len() && is_old_hangul_jungseong(chars[end]) {
                    end += 1;
                }
                while end < chars.len() && is_old_hangul_jongseong(chars[end]) {
                    end += 1;
                }
            } else {
                while end < chars.len() && is_old_hangul_jongseong(chars[end]) {
                    end += 1;
                }
            }
            while end < chars.len() && is_combining_mark(chars[end]) {
                end += 1;
            }
            let slice = &chars[start..end];
            let nfc_composed = match slice {
                [l, v] => try_compose_hangul_jamo(*l, *v, None),
                [l, v, t] => try_compose_hangul_jamo(*l, *v, Some(*t)),
                _ => None,
            };
            let cluster_text: String = slice.iter().collect();
            last_strong_script = ScriptGroup::Hangul;
            clusters.push(GraphemeCluster {
                text: cluster_text,
                nfc_composed,
                char_offset: base_char_offset + start,
                char_len: end - start,
                script: ScriptGroup::Hangul,
                kind: ClusterKind::OldHangulJamo,
            });
            i = end;
            continue;
        }

        // 3. Normal base character + trailing combining marks / variation selectors / ZWJ joins
        let mut end = i + 1;
        while end < chars.len() {
            let next = chars[end];
            if is_combining_mark(next) {
                end += 1;
            } else if next == '\u{200D}' && end + 1 < chars.len() {
                // Zero-width joiner binds the following scalar into the same grapheme cluster
                end += 2;
            } else {
                break;
            }
        }

        let script = ScriptGroup::classify_char(ch);
        if !matches!(script, ScriptGroup::Symbol) {
            last_strong_script = script;
        }
        let kind = if is_hancom_pua_char(ch) {
            ClusterKind::HancomPua
        } else {
            ClusterKind::Normal
        };
        let cluster_text: String = chars[start..end].iter().collect();
        clusters.push(GraphemeCluster {
            text: cluster_text,
            nfc_composed: None,
            char_offset: base_char_offset + start,
            char_len: end - start,
            script,
            kind,
        });
        i = end;
    }

    clusters
}

/// Shape a text slice into `Vec<ShapedCluster>` with full 7-script dispatch, `ratio`, `spacing`,
/// `rel_size`, `char_offset`, `use_kerning`, `use_font_space`, `auto_space_ea_en` / `auto_space_ea_num`,
/// Old Hangul Jamo composition, and Hancom PUA fallback metrics.
#[allow(clippy::too_many_arguments)]
pub fn shape_text_run(
    text: &str,
    char_shape_id: u16,
    char_shape: &CharShape,
    para_shape: &ParaShape,
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
    font_env: &FontEnvironment,
    base_char_offset: usize,
    prev_char_across_run: Option<char>,
) -> Vec<ShapedCluster> {
    let raw_clusters = segment_grapheme_clusters(text, base_char_offset);
    // Pre-resolve the 7 script styles once per run (O(7) instead of O(N))
    let script_styles: [ResolvedScriptStyle; 7] = std::array::from_fn(|idx| {
        let sg = ScriptGroup::from_index(idx).unwrap_or(ScriptGroup::Hangul);
        resolve_script_style(doc_info, doc_info_ext, font_env, char_shape, sg)
    });

    let mut shaped = Vec::with_capacity(raw_clusters.len());
    let mut prev_char = prev_char_across_run;
    let mut prev_font_id: Option<u16> = None;
    let mut prev_category: Option<FontCategory> = None;

    for cluster in raw_clusters {
        let style = script_styles[cluster.script.index()].clone();
        let display_text = if let Some(composed) = cluster.nfc_composed {
            composed.to_string()
        } else {
            cluster.text.clone()
        };
        let first_ch = display_text.chars().next().unwrap_or(' ');

        let auto_space_before_px = match prev_char {
            Some(p)
                if matches!(
                    cluster.kind,
                    ClusterKind::Normal | ClusterKind::OldHangulJamo | ClusterKind::HancomPua
                ) =>
            {
                compute_auto_space_gap_px(p, first_ch, para_shape, style.effective_size_px)
            }
            _ => 0.0,
        };

        let kerning_px = if style.use_kerning
            && prev_font_id == Some(style.font_id)
            && prev_category == Some(style.category)
            && cluster.kind == ClusterKind::Normal
            && let Some(p) = prev_char
        {
            measure_kerning_for_category_px(
                p,
                first_ch,
                style.category,
                style.effective_size_px,
                style.bold,
            ) * style.ratio
        } else {
            0.0
        };

        let base_advance_px = match cluster.kind {
            ClusterKind::HardLineBreak | ClusterKind::Tab | ClusterKind::SoftHyphen => 0.0,
            ClusterKind::Whitespace | ClusterKind::NonBreakingSpace => {
                if first_ch == '\u{3000}' {
                    // Full-width ideographic space
                    style.effective_size_px
                } else {
                    measure_font_space_advance_px(
                        style.category,
                        style.effective_size_px,
                        style.bold,
                        style.use_font_space,
                    )
                }
            }
            ClusterKind::OldHangulJamo => {
                if let Some(composed) = cluster.nfc_composed {
                    measure_glyph_advance_for_category_px(
                        composed,
                        style.category,
                        style.effective_size_px,
                        style.bold,
                    )
                } else {
                    // Archaic conjoining Jamo sequence occupies a single 1-em syllable cell
                    let lead_adv = measure_glyph_advance_for_category_px(
                        first_ch,
                        style.category,
                        style.effective_size_px,
                        style.bold,
                    );
                    lead_adv.max(style.effective_size_px * 0.90)
                }
            }
            ClusterKind::HancomPua => {
                let raw = measure_glyph_advance_for_category_px(
                    first_ch,
                    style.category,
                    style.effective_size_px,
                    style.bold,
                );
                raw.max(style.effective_size_px * 0.85)
            }
            ClusterKind::Normal => {
                if is_pua_char(first_ch) {
                    style.effective_size_px.max(1.0)
                } else if is_old_hangul_combining_jamo(first_ch) {
                    style.effective_size_px * 0.85
                } else {
                    measure_glyph_advance_for_category_px(
                        first_ch,
                        style.category,
                        style.effective_size_px,
                        style.bold,
                    )
                }
            }
            ClusterKind::InlineObject => 0.0,
        };

        let glyph_advance_px = base_advance_px * style.ratio;
        let tracking_px = match cluster.kind {
            ClusterKind::HardLineBreak | ClusterKind::Tab | ClusterKind::SoftHyphen => 0.0,
            _ => style.effective_size_px * (f64::from(style.spacing_percent) / 100.0),
        };

        let track_prev = !matches!(
            cluster.kind,
            ClusterKind::HardLineBreak | ClusterKind::Tab | ClusterKind::SoftHyphen
        );
        if track_prev {
            prev_char = Some(first_ch);
            prev_font_id = Some(style.font_id);
            prev_category = Some(style.category);
        } else {
            prev_char = None;
            prev_font_id = None;
            prev_category = None;
        }

        shaped.push(ShapedCluster {
            text: display_text,
            original_text: cluster.text,
            logical_start: cluster.char_offset,
            char_len: cluster.char_len,
            script: cluster.script,
            kind: cluster.kind,
            char_shape_id,
            style,
            glyph_advance_px,
            kerning_px,
            tracking_px,
            auto_space_before_px,
            extra_justify_px: 0.0,
            condense_delta_px: 0.0,
            inline_ascent_px: None,
            inline_descent_px: None,
        });
    }

    shaped
}

/// Attempt to compress a candidate line's cluster advances using `ParaShape.condense` (`0..=75%`)
/// per Spec §1.2. If compressing inter-character/inter-word spacing down to `(100 - condense)%`
/// fits within `target_width_px`, applies the exact minimum proportional compression and returns `true`.
pub fn apply_condense_to_clusters(
    clusters: &mut [ShapedCluster],
    target_width_px: f64,
    condense_percent: u8,
) -> bool {
    let condense = condense_percent.min(75);
    if condense == 0 || clusters.is_empty() {
        return false;
    }
    let current_width: f64 = clusters.iter().map(ShapedCluster::total_advance_px).sum();
    if current_width <= target_width_px {
        return true;
    }
    let overflow = current_width - target_width_px;
    let max_compress_fraction = f64::from(condense) / 100.0;

    // Compressible capacity: inter-word spaces can shrink up to `condense%` of their width,
    // and non-space glyphs can tighten inter-character spacing up to `condense% * 0.25` of advance.
    let capacities: Vec<f64> = clusters
        .iter()
        .map(|c| {
            let adv = c.natural_advance_px();
            if adv <= 0.0 {
                0.0
            } else if c.is_whitespace() || c.kind == ClusterKind::NonBreakingSpace {
                adv * max_compress_fraction
            } else {
                (adv * max_compress_fraction * 0.25)
                    + c.auto_space_before_px * max_compress_fraction
            }
        })
        .collect();

    let total_capacity: f64 = capacities.iter().sum();
    if total_capacity + 1e-6 < overflow {
        return false;
    }

    let scale = (overflow / total_capacity).clamp(0.0, 1.0);
    for (cluster, cap) in clusters.iter_mut().zip(capacities.iter()) {
        if *cap > 0.0 {
            cluster.condense_delta_px -= cap * scale;
        }
    }
    true
}
