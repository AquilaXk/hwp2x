//! Hz-Program Font Micro-Expansion Solver.
//!
//! Implements Hermann Zapf / Peter Karow style discrete horizontal glyph micro-scaling
//! (`±2%` in `0.25%` steps by default) to minimize unsightly justification whitespace
//! rivers while respecting per-character stretchability weights (Hangul/Latin letters
//! tolerate micro-expansion gracefully, whereas digits and punctuation resist distortion).

use crate::model::ScriptGroup;
use crate::renderer::typeset::script::ShapedCluster;

/// Default maximum horizontal glyph shrinkage (`-2.0%`).
pub const HZ_DEFAULT_MAX_SHRINK_PERCENT: f64 = -2.0;
/// Default maximum horizontal glyph stretch (`+2.0%`).
pub const HZ_DEFAULT_MAX_STRETCH_PERCENT: f64 = 2.0;
/// Default discrete quantization step (`0.25%`, giving 17 levels across `[-2.0%, +2.0%]`).
pub const HZ_DEFAULT_STEP_PERCENT: f64 = 0.25;

/// Character stretchability class governing how strongly a glyph participates in Hz micro-scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StretchClass {
    /// Korean Hangul syllables and Jamo (highest stretchability tolerance).
    Hangul,
    /// Latin, Greek, Cyrillic, and other alphabetic letters.
    LatinLetter,
    /// Hanja / Kanji / Kana ideographs and syllabaries.
    Ideograph,
    /// Numeric digits (lower stretchability to preserve tabular visual weight).
    Digit,
    /// Currency, math, and technical symbols.
    Symbol,
    /// Punctuation and brackets (strongly protected against horizontal distortion).
    Punctuation,
    /// Whitespace (never glyph-scaled; absorbs residual justification slack instead).
    Whitespace,
    /// Non-scalable control, tab, line break, or combining mark.
    NonScalable,
}

/// Per-class stretchability weight factors in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HzStretchWeights {
    pub hangul: f64,
    pub latin_letter: f64,
    pub ideograph: f64,
    pub digit: f64,
    pub symbol: f64,
    pub punctuation: f64,
}

impl Default for HzStretchWeights {
    fn default() -> Self {
        Self::balanced()
    }
}

impl HzStretchWeights {
    /// Balanced micro-typography weights: letters & Hangul scale cleanly while digits and
    /// punctuation remain optically crisp.
    pub const fn balanced() -> Self {
        Self {
            hangul: 1.0,
            latin_letter: 0.95,
            ideograph: 0.90,
            digit: 0.45,
            symbol: 0.35,
            punctuation: 0.25,
        }
    }

    /// Strict book weights protecting digits and punctuation even further.
    pub const fn strict() -> Self {
        Self {
            hangul: 1.0,
            latin_letter: 0.90,
            ideograph: 0.85,
            digit: 0.25,
            symbol: 0.20,
            punctuation: 0.10,
        }
    }

    /// Return the normalized stretchability weight in `[0.0, 1.0]` for `class`.
    #[inline]
    pub fn weight_for(&self, class: StretchClass) -> f64 {
        match class {
            StretchClass::Hangul => self.hangul.clamp(0.0, 1.0),
            StretchClass::LatinLetter => self.latin_letter.clamp(0.0, 1.0),
            StretchClass::Ideograph => self.ideograph.clamp(0.0, 1.0),
            StretchClass::Digit => self.digit.clamp(0.0, 1.0),
            StretchClass::Symbol => self.symbol.clamp(0.0, 1.0),
            StretchClass::Punctuation => self.punctuation.clamp(0.0, 1.0),
            StretchClass::Whitespace | StretchClass::NonScalable => 0.0,
        }
    }
}

/// Classify a Unicode scalar value into its Hz [`StretchClass`].
pub fn classify_stretch_class(ch: char) -> StretchClass {
    if ch.is_control() || ch == '\u{00AD}' {
        return StretchClass::NonScalable;
    }
    if ch.is_whitespace() {
        return StretchClass::Whitespace;
    }
    if ch.is_ascii_digit() || matches!(ch as u32, 0xFF10..=0xFF19) {
        return StretchClass::Digit;
    }
    if is_optical_punctuation(ch) {
        return StretchClass::Punctuation;
    }
    match ScriptGroup::classify_char(ch) {
        ScriptGroup::Hangul => StretchClass::Hangul,
        ScriptGroup::Hanja | ScriptGroup::Japanese => StretchClass::Ideograph,
        ScriptGroup::Latin => {
            if ch.is_alphabetic() {
                StretchClass::LatinLetter
            } else {
                StretchClass::Symbol
            }
        }
        ScriptGroup::Symbol => StretchClass::Symbol,
        ScriptGroup::Other | ScriptGroup::User => {
            if ch.is_alphabetic() {
                StretchClass::LatinLetter
            } else {
                StretchClass::Symbol
            }
        }
    }
}

#[inline]
fn is_optical_punctuation(ch: char) -> bool {
    ch.is_ascii_punctuation()
        || matches!(
            ch as u32,
            0x00A1
                | 0x00AB
                | 0x00B7
                | 0x00BB
                | 0x00BF
                | 0x2010..=0x2027
                | 0x2030..=0x205E
                | 0x3001..=0x301F
                | 0x30FB
                | 0xFE30..=0xFE6B
                | 0xFF01..=0xFF0F
                | 0xFF1A..=0xFF20
                | 0xFF3B..=0xFF40
                | 0xFF5B..=0xFF65
        )
}

/// Configuration for the Hz-program font micro-expansion solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HzConfig {
    /// Minimum allowed horizontal scaling percentage (negative = shrink, e.g. `-2.0`).
    pub max_shrink_percent: f64,
    /// Maximum allowed horizontal scaling percentage (positive = expand, e.g. `+2.0`).
    pub max_stretch_percent: f64,
    /// Discrete quantization step in percentage points (e.g. `0.25` for `0.25%` steps).
    pub step_percent: f64,
    /// Per-character stretchability weights.
    pub weights: HzStretchWeights,
    /// Lower comfortable inter-word space multiplier before tightness penalty ramps up.
    pub ideal_space_min_ratio: f64,
    /// Upper comfortable inter-word space multiplier before river penalty ramps up.
    pub ideal_space_max_ratio: f64,
    /// Relative penalty on glyph distortion compared to whitespace rivers.
    pub distortion_penalty: f64,
}

impl Default for HzConfig {
    fn default() -> Self {
        Self::standard()
    }
}

impl HzConfig {
    /// Standard Hz-program settings: `±2.0%` range in `0.25%` discrete steps.
    pub const fn standard() -> Self {
        Self {
            max_shrink_percent: HZ_DEFAULT_MAX_SHRINK_PERCENT,
            max_stretch_percent: HZ_DEFAULT_MAX_STRETCH_PERCENT,
            step_percent: HZ_DEFAULT_STEP_PERCENT,
            weights: HzStretchWeights::balanced(),
            ideal_space_min_ratio: 0.80,
            ideal_space_max_ratio: 1.35,
            distortion_penalty: 0.35,
        }
    }

    /// Disabled Hz expansion (`0%` shrink and `0%` stretch).
    pub const fn disabled() -> Self {
        Self {
            max_shrink_percent: 0.0,
            max_stretch_percent: 0.0,
            step_percent: HZ_DEFAULT_STEP_PERCENT,
            weights: HzStretchWeights::balanced(),
            ideal_space_min_ratio: 0.80,
            ideal_space_max_ratio: 1.35,
            distortion_penalty: 0.35,
        }
    }

    /// Sanitized discrete step size in percentage points (`>= 0.05`).
    #[inline]
    pub fn effective_step(&self) -> f64 {
        self.step_percent.clamp(0.05, 1.0)
    }

    /// Sanitized shrink lower bound (`<= 0.0`).
    #[inline]
    pub fn effective_min(&self) -> f64 {
        self.max_shrink_percent.clamp(-5.0, 0.0)
    }

    /// Sanitized stretch upper bound (`>= 0.0`).
    #[inline]
    pub fn effective_max(&self) -> f64 {
        self.max_stretch_percent.clamp(0.0, 5.0)
    }
}

/// Quantize a raw percentage scaling value to the nearest discrete `step_percent`
/// clamped inside `[max_shrink_percent, max_stretch_percent]`.
#[inline]
pub fn quantize_hz_step(raw_percent: f64, config: &HzConfig) -> f64 {
    let step = config.effective_step();
    let min_p = config.effective_min();
    let max_p = config.effective_max();
    let clamped = raw_percent.clamp(min_p, max_p);
    let steps = (clamped / step).round();
    let quantized = (steps * step).clamp(min_p, max_p);
    if quantized.abs() < 1e-12 {
        0.0
    } else {
        quantized
    }
}

/// Lightweight glyph input descriptor for standalone Hz line solving.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HzGlyphInput {
    pub ch: char,
    pub advance_px: f64,
    pub is_whitespace: bool,
    pub is_scalable: bool,
}

impl HzGlyphInput {
    /// Construct a normal glyph input from a character and advance width.
    pub fn new(ch: char, advance_px: f64) -> Self {
        let is_ws = ch.is_whitespace();
        let is_scalable = !is_ws && !ch.is_control() && ch != '\u{00AD}';
        Self {
            ch,
            advance_px: advance_px.max(0.0),
            is_whitespace: is_ws,
            is_scalable,
        }
    }
}

/// Per-glyph scaling result produced by the Hz solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HzGlyphScale {
    pub glyph_index: usize,
    pub stretch_class: StretchClass,
    pub weight: f64,
    /// Discrete horizontal scale delta in percentage points (e.g. `+1.25` for `+1.25%`).
    pub scale_percent: f64,
    /// Multiplicative horizontal scale factor (`1.0 + scale_percent / 100.0`).
    pub scale_factor: f64,
    /// Net horizontal advance delta in CSS px.
    pub advance_delta_px: f64,
    /// Resulting scaled advance width (`(original_advance + advance_delta_px).max(0.0)`).
    pub scaled_advance_px: f64,
}

/// Complete Hz micro-expansion solution for a single visual line.
#[derive(Debug, Clone, PartialEq)]
pub struct HzLineSolution {
    /// Optimal discrete line-level scaling step chosen in percentage points.
    pub line_scale_percent: f64,
    /// Per-glyph quantized horizontal scales.
    pub glyph_scales: Vec<HzGlyphScale>,
    /// Original line width before Hz micro-expansion (px).
    pub original_width_px: f64,
    /// Resulting line width after Hz micro-expansion (px).
    pub expanded_width_px: f64,
    /// Net width change contributed by glyph micro-expansion (`expanded_width_px - original_width_px`).
    pub width_delta_px: f64,
    /// Justification slack before Hz (`target_width_px - original_width_px`).
    pub original_slack_px: f64,
    /// Residual justification slack remaining for inter-word/inter-char spacing after Hz.
    pub residual_slack_px: f64,
    /// Extra px each inter-word space would need WITHOUT Hz (`0.0` if no spaces).
    pub space_expansion_before_px: f64,
    /// Extra px each inter-word space needs WITH Hz (`0.0` if no spaces).
    pub space_expansion_after_px: f64,
    /// Whitespace river badness metric before Hz (lower is better).
    pub river_score_before: f64,
    /// Whitespace river badness metric after Hz (lower is better).
    pub river_score_after: f64,
}

/// Compute the whitespace river badness metric for a line with `slack_px` to distribute.
fn compute_river_badness(
    slack_px: f64,
    space_count: usize,
    total_space_width_px: f64,
    char_gap_count: usize,
    avg_glyph_width_px: f64,
    config: &HzConfig,
) -> f64 {
    if space_count > 0 {
        let avg_space = (total_space_width_px / space_count as f64).max(2.0);
        let extra_per_space = slack_px / space_count as f64;
        let ratio = (avg_space + extra_per_space) / avg_space;

        if ratio <= 0.45 {
            // Severely crushed words — steep penalty
            let deficit = 0.45 - ratio;
            return 250.0 + deficit * deficit * 1000.0;
        }
        let mut score = (ratio - 1.0) * (ratio - 1.0) * 10.0;
        if ratio > config.ideal_space_max_ratio {
            let excess = ratio - config.ideal_space_max_ratio;
            score += excess * excess * 80.0 + excess * excess * excess * 40.0;
        } else if ratio < config.ideal_space_min_ratio {
            let deficit = config.ideal_space_min_ratio - ratio;
            score += deficit * deficit * 90.0;
        }
        score
    } else if char_gap_count > 0 {
        // Pure CJK/Hangul line without spaces: penalize inter-character tracking distortion.
        let em = avg_glyph_width_px.max(4.0);
        let gap_em = (slack_px / char_gap_count as f64) / em;
        let mut score = gap_em * gap_em * 120.0;
        if gap_em < -0.02 {
            let overlap = -gap_em - 0.02;
            score += 200.0 + overlap * overlap * 1200.0;
        }
        score
    } else {
        slack_px * slack_px
    }
}

/// Build per-glyph quantized scales for a candidate line-level percentage `candidate_pct`.
fn evaluate_candidate_scales(
    glyphs: &[HzGlyphInput],
    classes: &[StretchClass],
    weights: &[f64],
    candidate_pct: f64,
    config: &HzConfig,
) -> (f64, Vec<HzGlyphScale>) {
    let mut delta_sum = 0.0;
    let mut scales = Vec::with_capacity(glyphs.len());

    for (idx, g) in glyphs.iter().enumerate() {
        let class = classes[idx];
        let w = weights[idx];
        let glyph_pct = if g.is_scalable && w > 0.0 {
            quantize_hz_step(candidate_pct * w, config)
        } else {
            0.0
        };
        let delta = g.advance_px * (glyph_pct / 100.0);
        let scaled = (g.advance_px + delta).max(0.0);
        delta_sum += scaled - g.advance_px;
        scales.push(HzGlyphScale {
            glyph_index: idx,
            stretch_class: class,
            weight: w,
            scale_percent: glyph_pct,
            scale_factor: 1.0 + glyph_pct / 100.0,
            advance_delta_px: scaled - g.advance_px,
            scaled_advance_px: scaled,
        });
    }

    (delta_sum, scales)
}

/// Solve optimal discrete Hz-program micro-expansion for `glyphs` targeting `target_width_px`.
pub fn solve_hz_expansion(
    glyphs: &[HzGlyphInput],
    target_width_px: f64,
    config: &HzConfig,
) -> HzLineSolution {
    let original_width_px: f64 = glyphs.iter().map(|g| g.advance_px).sum();
    let original_slack_px = target_width_px - original_width_px;

    let mut classes = Vec::with_capacity(glyphs.len());
    let mut weights = Vec::with_capacity(glyphs.len());
    let mut space_count = 0usize;
    let mut total_space_width_px = 0.0;
    let mut non_space_count = 0usize;
    let mut non_space_width_px = 0.0;

    for g in glyphs {
        let class = if g.is_whitespace {
            StretchClass::Whitespace
        } else if !g.is_scalable {
            StretchClass::NonScalable
        } else {
            classify_stretch_class(g.ch)
        };
        let w = if g.is_scalable && !g.is_whitespace {
            config.weights.weight_for(class)
        } else {
            0.0
        };
        if g.is_whitespace {
            space_count += 1;
            total_space_width_px += g.advance_px;
        } else if g.advance_px > 0.0 {
            non_space_count += 1;
            non_space_width_px += g.advance_px;
        }
        classes.push(class);
        weights.push(w);
    }

    let char_gap_count = non_space_count.saturating_sub(1);
    let avg_glyph_w = if non_space_count > 0 {
        non_space_width_px / non_space_count as f64
    } else {
        12.0
    };

    let river_score_before = compute_river_badness(
        original_slack_px,
        space_count,
        total_space_width_px,
        char_gap_count,
        avg_glyph_w,
        config,
    );
    let space_expansion_before_px = if space_count > 0 {
        original_slack_px / space_count as f64
    } else {
        0.0
    };

    let step = config.effective_step();
    let min_p = config.effective_min();
    let max_p = config.effective_max();
    let max_abs_limit = min_p.abs().max(max_p.abs()).max(0.25);

    let min_step_idx = (min_p / step).ceil() as i32;
    let max_step_idx = (max_p / step).floor() as i32;

    let mut best_pct: f64 = 0.0;
    let mut best_total_cost = river_score_before;
    let mut best_river_score = river_score_before;
    let mut best_delta = 0.0;
    let mut best_scales: Option<Vec<HzGlyphScale>> = None;

    for k in min_step_idx..=max_step_idx {
        let candidate_pct = quantize_hz_step(f64::from(k) * step, config);
        // Never scale in the wrong direction relative to slack.
        if (original_slack_px > 1e-6 && candidate_pct < 0.0)
            || (original_slack_px < -1e-6 && candidate_pct > 0.0)
        {
            continue;
        }
        let (delta_w, scales) =
            evaluate_candidate_scales(glyphs, &classes, &weights, candidate_pct, config);
        let residual_slack = original_slack_px - delta_w;

        // Avoid flipping an underfull line into an overfull line unless tiny rounding noise.
        if original_slack_px > 0.0 && residual_slack < -0.25 {
            continue;
        }

        let river_cost = compute_river_badness(
            residual_slack,
            space_count,
            total_space_width_px,
            char_gap_count,
            avg_glyph_w,
            config,
        );
        let norm_scale = candidate_pct / max_abs_limit;
        let distortion_cost = config.distortion_penalty * norm_scale * norm_scale;
        let total_cost = river_cost + distortion_cost;

        if total_cost + 1e-9 < best_total_cost
            || ((total_cost - best_total_cost).abs() <= 1e-9
                && candidate_pct.abs() < best_pct.abs())
        {
            best_total_cost = total_cost;
            best_river_score = river_cost;
            best_pct = candidate_pct;
            best_delta = delta_w;
            best_scales = Some(scales);
        }
    }

    let glyph_scales = best_scales
        .unwrap_or_else(|| evaluate_candidate_scales(glyphs, &classes, &weights, 0.0, config).1);
    let expanded_width_px = original_width_px + best_delta;
    let residual_slack_px = target_width_px - expanded_width_px;
    let space_expansion_after_px = if space_count > 0 {
        residual_slack_px / space_count as f64
    } else {
        0.0
    };

    HzLineSolution {
        line_scale_percent: best_pct,
        glyph_scales,
        original_width_px,
        expanded_width_px,
        width_delta_px: best_delta,
        original_slack_px,
        residual_slack_px,
        space_expansion_before_px,
        space_expansion_after_px,
        river_score_before,
        river_score_after: best_river_score,
    }
}

/// Apply Hz-program micro-expansion directly to a line's visible [`ShapedCluster`] slice,
/// updating `glyph_advance_px` and `style.ratio` on each scaled cluster.
pub fn apply_hz_to_clusters(
    clusters: &mut [ShapedCluster],
    target_width_px: f64,
    config: &HzConfig,
) -> HzLineSolution {
    let inputs: Vec<HzGlyphInput> = clusters
        .iter()
        .map(|c| {
            let ch = c.primary_char().unwrap_or(' ');
            let is_ws = c.is_whitespace();
            let is_scalable = !is_ws
                && !c.is_tab()
                && !c.is_hard_break()
                && !c.is_soft_hyphen()
                && c.glyph_advance_px > 0.0;
            HzGlyphInput {
                ch,
                advance_px: c.natural_advance_px(),
                is_whitespace: is_ws,
                is_scalable,
            }
        })
        .collect();

    let solution = solve_hz_expansion(&inputs, target_width_px, config);
    for (cluster, scale) in clusters.iter_mut().zip(&solution.glyph_scales) {
        if scale.scale_percent.abs() > 1e-9 {
            cluster.style.ratio = (cluster.style.ratio * scale.scale_factor).clamp(0.50, 2.00);
            cluster.glyph_advance_px = (cluster.glyph_advance_px * scale.scale_factor).max(0.0);
        }
    }
    solution
}
