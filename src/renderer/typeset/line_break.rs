//! Hancom Line-Breaking, Kinsoku Prohibition (`금칙 처리`), Variable Float-Segment Wrapping,
//! and `LINE_SEG` Reconciliation (Spec §1.3, §1.9).

use crate::model::{
    BreakLatinWord, BreakNonLatinWord, ForbiddenChar, LineSeg, ParaShape, ScriptGroup,
};
use crate::renderer::typeset::script::{
    ClusterKind, ShapedCluster, apply_condense_to_clusters, hwp_to_px,
};
use std::collections::HashSet;

/// Default Hancom line-start prohibited characters (`행두 금칙 문자`):
/// closing brackets/quotes, sentence/clause punctuation, postfix units, and Japanese small kana.
pub const DEFAULT_LINE_START_PROHIBITED: &str = ")]}>\"'.,!?;:%‰℃℉°′″~·…—–‐‑―\
     〉》」』】〕〗〙〛）］｝＇＂．，：；！？％\
     。、・ー々〆〇\
     ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮヵヶ\
     ”’›»";

/// Default Hancom line-end prohibited characters (`행말 금칙 문자`):
/// opening brackets/quotes, prefix currency symbols, and number sign.
pub const DEFAULT_LINE_END_PROHIBITED: &str = "([{<₩$¥€£¢#\
     〈《「『【〔〖〘〚（［｛＇＂￥＄￡￠\
     “‘‹«";

/// Configured Kinsoku rule set combining Hancom defaults with optional document-level
/// `ForbiddenChar` (`HWPTAG_FORBIDDEN_CHAR` / `<hh:forbiddenWordList>`) overrides.
#[derive(Debug, Clone)]
pub struct KinsokuRules {
    pub enabled: bool,
    start_prohibited: HashSet<char>,
    end_prohibited: HashSet<char>,
}

impl Default for KinsokuRules {
    fn default() -> Self {
        Self::hancom_default()
    }
}

impl KinsokuRules {
    pub fn hancom_default() -> Self {
        Self {
            enabled: true,
            start_prohibited: DEFAULT_LINE_START_PROHIBITED.chars().collect(),
            end_prohibited: DEFAULT_LINE_END_PROHIBITED.chars().collect(),
        }
    }

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            start_prohibited: HashSet::new(),
            end_prohibited: HashSet::new(),
        }
    }

    /// Merge document-level `ForbiddenChar` overrides into this rule set.
    /// In Hancom's `ForbiddenChar`: `leading_forbidden` augments line-start prohibition,
    /// `following_forbidden` augments line-end prohibition.
    pub fn with_forbidden_char(mut self, fc: &ForbiddenChar) -> Self {
        for ch in fc.leading_forbidden.chars() {
            if !ch.is_control() {
                self.start_prohibited.insert(ch);
            }
        }
        for ch in fc.following_forbidden.chars() {
            if !ch.is_control() {
                self.end_prohibited.insert(ch);
            }
        }
        self
    }

    /// Add an explicit line-start prohibited character (`행두 금칙`).
    pub fn add_start_prohibited(&mut self, ch: char) {
        self.start_prohibited.insert(ch);
    }

    /// Add an explicit line-end prohibited character (`행말 금칙`).
    pub fn add_end_prohibited(&mut self, ch: char) {
        self.end_prohibited.insert(ch);
    }

    #[inline]
    pub fn is_line_start_prohibited(&self, ch: char) -> bool {
        self.enabled && self.start_prohibited.contains(&ch)
    }

    #[inline]
    pub fn is_line_end_prohibited(&self, ch: char) -> bool {
        self.enabled && self.end_prohibited.contains(&ch)
    }
}

/// How a wrapped line terminated (governs `Justify` eligibility in Spec §1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineBreakKind {
    /// Soft automatic wrap due to width constraint (eligible for `Justify`).
    SoftWrap,
    /// Soft wrap with an automatically inserted or activated hyphen (`BreakLatinWord::Hyphenation`).
    HyphenatedWrap,
    /// Explicit hard line break (`\n` / `InlineControl::LineBreak`, NOT eligible for `Justify`).
    ExplicitBreak,
    /// Natural final line of the paragraph (NOT eligible for `Justify`).
    EndOfParagraph,
}

/// A single broken visual line before or after justification and vertical positioning.
#[derive(Debug, Clone, PartialEq)]
pub struct BrokenLine {
    /// 0-based line index within the paragraph.
    pub line_index: usize,
    /// Horizontal slot origin X for this line (from float-segment or paragraph indent).
    pub slot_x: f64,
    /// Available horizontal width for this line (px).
    pub available_width_px: f64,
    /// Logical char offset of the first cluster in this line.
    pub logical_start: usize,
    /// Logical char offset immediately past the last cluster in this line.
    pub logical_end: usize,
    /// Shaped clusters belonging to this line (excluding dropped hard-break control).
    pub clusters: Vec<ShapedCluster>,
    /// Visual ink width excluding trailing soft-wrap whitespace (px).
    pub trimmed_width_px: f64,
    /// Total raw width including trailing whitespace (px).
    pub raw_width_px: f64,
    pub break_kind: LineBreakKind,
    /// Whether `ParaShape.condense` compression was activated to fit this line.
    pub condensed: bool,
    /// True if a synthetic `-` hyphen was inserted at the end of this line during hyphenation.
    pub trailing_hyphen_inserted: bool,
    /// True if this line contains a right/center/decimal tab lock (suppressing `Justify`).
    pub has_tab_alignment_lock: bool,
}

impl BrokenLine {
    /// Recompute `trimmed_width_px` and `raw_width_px` from `self.clusters`.
    pub fn recompute_widths(&mut self) {
        self.raw_width_px = self
            .clusters
            .iter()
            .map(ShapedCluster::total_advance_px)
            .sum();
        let mut trim_end = self.clusters.len();
        if matches!(self.break_kind, LineBreakKind::SoftWrap) {
            while trim_end > 0 && self.clusters[trim_end - 1].is_whitespace() {
                trim_end -= 1;
            }
        }
        self.trimmed_width_px = self.clusters[..trim_end]
            .iter()
            .map(ShapedCluster::total_advance_px)
            .sum();
    }

    /// Index slice end excluding trailing soft-wrap spaces (for underline/justification trimming).
    pub fn visible_cluster_count(&self) -> usize {
        let mut n = self.clusters.len();
        if matches!(self.break_kind, LineBreakKind::SoftWrap) {
            while n > 0 && self.clusters[n - 1].is_whitespace() {
                n -= 1;
            }
        }
        n
    }
}

/// Returns `true` if `cluster` is part of a Latin alphanumeric word token.
#[inline]
fn is_latin_word_cluster(c: &ShapedCluster) -> bool {
    if c.kind != ClusterKind::Normal {
        return false;
    }
    let Some(ch) = c.primary_char() else {
        return false;
    };
    ch.is_ascii_alphanumeric()
        || ch == '\''
        || ch == '_'
        || (c.script == ScriptGroup::Latin && ch.is_alphabetic())
}

/// Returns `true` if `cluster` is a non-Latin (Hangul/Hanja/Japanese) word body character.
#[inline]
fn is_non_latin_word_cluster(c: &ShapedCluster) -> bool {
    matches!(
        c.kind,
        ClusterKind::Normal | ClusterKind::OldHangulJamo | ClusterKind::HancomPua
    ) && matches!(
        c.script,
        ScriptGroup::Hangul | ScriptGroup::Hanja | ScriptGroup::Japanese
    )
}

/// Returns `true` if `ch` is a Latin ASCII vowel (used for lightweight syllable hyphenation).
#[inline]
fn is_latin_vowel(ch: char) -> bool {
    matches!(ch.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u' | 'y')
}

/// Returns `true` if a break is allowed strictly between `clusters[idx - 1]` and `clusters[idx]`
/// according to Hancom's `BreakLatinWord`, `BreakNonLatinWord`, explicit controls, and `KinsokuRules`.
pub fn can_break_between(
    clusters: &[ShapedCluster],
    idx: usize,
    para_shape: &ParaShape,
    kinsoku: &KinsokuRules,
) -> bool {
    if idx == 0 || idx >= clusters.len() {
        return false;
    }
    let prev = &clusters[idx - 1];
    let next = &clusters[idx];

    // Never break adjacent to NonBreakingSpace or non-breaking hyphen (U+2011)
    if prev.kind == ClusterKind::NonBreakingSpace || next.kind == ClusterKind::NonBreakingSpace {
        return false;
    }
    if prev.primary_char() == Some('\u{2011}') || next.primary_char() == Some('\u{2011}') {
        return false;
    }

    // Soft hyphen explicitly invites a break right after it
    if prev.is_soft_hyphen() {
        return true;
    }

    // Explicit ASCII hyphen `-` allows breaking after it (unless followed by start-prohibited)
    if prev.primary_char() == Some('-') && !next.is_whitespace() {
        return !next
            .primary_char()
            .is_some_and(|c| kinsoku.is_line_start_prohibited(c));
    }

    // Whitespace always creates a break opportunity right after the space
    if prev.is_whitespace() {
        return true;
    }

    // Check Kinsoku line-start / line-end prohibitions
    if let Some(nc) = next.primary_char()
        && kinsoku.is_line_start_prohibited(nc)
    {
        return false;
    }
    if let Some(pc) = prev.primary_char()
        && kinsoku.is_line_end_prohibited(pc)
    {
        return false;
    }

    // Latin word wrapping policy
    if is_latin_word_cluster(prev) && is_latin_word_cluster(next) {
        return match para_shape.break_latin_word {
            BreakLatinWord::KeepWord => false,
            BreakLatinWord::BreakWord => true,
            BreakLatinWord::Hyphenation => is_heuristic_syllable_break(clusters, idx),
        };
    }

    // Non-Latin (Hangul/CJK) wrapping policy
    if is_non_latin_word_cluster(prev) && is_non_latin_word_cluster(next) {
        return match para_shape.break_non_latin_word {
            BreakNonLatinWord::Word => false,
            BreakNonLatinWord::Char => true,
        };
    }

    // In `BreakNonLatinWord::Word` (어절 단위), also keep punctuation/digits attached to
    // the same whitespace-delimited eojeol unless next is whitespace.
    if para_shape.break_non_latin_word == BreakNonLatinWord::Word
        && !next.is_whitespace()
        && !prev.is_tab()
        && !next.is_tab()
    {
        return false;
    }

    // Transition between scripts or into whitespace
    true
}

/// Lightweight deterministic Latin syllable break heuristic for `BreakLatinWord::Hyphenation`
/// when no explicit soft hyphen (`U+00AD`) is present. Requires at least 2 characters before
/// and 2 characters after the break inside the Latin word.
fn is_heuristic_syllable_break(clusters: &[ShapedCluster], idx: usize) -> bool {
    // Find enclosing Latin word boundaries [word_start, word_end)
    let mut word_start = idx;
    while word_start > 0 && is_latin_word_cluster(&clusters[word_start - 1]) {
        word_start -= 1;
    }
    let mut word_end = idx;
    while word_end < clusters.len() && is_latin_word_cluster(&clusters[word_end]) {
        word_end += 1;
    }
    let left_len = idx - word_start;
    let right_len = word_end - idx;
    if left_len < 2 || right_len < 2 {
        return false;
    }
    let Some(prev_ch) = clusters[idx - 1].primary_char() else {
        return false;
    };
    let Some(next_ch) = clusters[idx].primary_char() else {
        return false;
    };
    if !prev_ch.is_ascii_alphabetic() || !next_ch.is_ascii_alphabetic() {
        return false;
    }
    let left_has_vowel = clusters[word_start..idx]
        .iter()
        .filter_map(ShapedCluster::primary_char)
        .any(is_latin_vowel);
    let right_has_vowel = clusters[idx..word_end]
        .iter()
        .filter_map(ShapedCluster::primary_char)
        .any(is_latin_vowel);
    if !left_has_vowel || !right_has_vowel {
        return false;
    }
    // Classic VC-CV or V-CV syllable split
    (!is_latin_vowel(prev_ch) && !is_latin_vowel(next_ch))
        || (is_latin_vowel(prev_ch) && !is_latin_vowel(next_ch))
}

/// Break a shaped cluster stream into visual lines using uniform line width (with optional
/// first-line indent and hanging indent derived from `para_shape`).
pub fn break_into_lines(
    clusters: &[ShapedCluster],
    base_width_px: f64,
    para_shape: &ParaShape,
    kinsoku: &KinsokuRules,
) -> Vec<BrokenLine> {
    let margin_left = hwp_to_px(para_shape.margin_left).max(0.0);
    let margin_right = hwp_to_px(para_shape.margin_right).max(0.0);
    let indent = hwp_to_px(para_shape.indent);

    // Positive indent indents the first line; negative indent is a hanging indent on lines >= 1.
    let first_x = margin_left + indent.max(0.0);
    let rest_x = margin_left + (-indent).max(0.0);
    let first_w = (base_width_px - first_x - margin_right).max(16.0);
    let rest_w = (base_width_px - rest_x - margin_right).max(16.0);

    let segments = [(first_x, first_w), (rest_x, rest_w)];
    break_into_lines_with_segments(clusters, &segments, para_shape, kinsoku)
}

/// Break a shaped cluster stream into visual lines honoring variable per-line horizontal segments
/// `&[(slot_x, slot_width)]` (for example, computed per line by `float_placement` around floating
/// exclusion zones!).
///
/// If a paragraph produces more lines than `line_segments.len()`, the last segment in
/// `line_segments` is repeated for all subsequent lines.
pub fn break_into_lines_with_segments(
    clusters: &[ShapedCluster],
    line_segments: &[(f64, f64)],
    para_shape: &ParaShape,
    kinsoku: &KinsokuRules,
) -> Vec<BrokenLine> {
    let fallback_slot = line_segments.last().copied().unwrap_or((0.0, 400.0));
    let slot_for = |line_idx: usize| -> (f64, f64) {
        let (x, w) = line_segments
            .get(line_idx)
            .copied()
            .unwrap_or(fallback_slot);
        (x, w.max(8.0))
    };

    if clusters.is_empty() {
        let (slot_x, avail_w) = slot_for(0);
        return vec![BrokenLine {
            line_index: 0,
            slot_x,
            available_width_px: avail_w,
            logical_start: 0,
            logical_end: 0,
            clusters: Vec::new(),
            trimmed_width_px: 0.0,
            raw_width_px: 0.0,
            break_kind: LineBreakKind::EndOfParagraph,
            condensed: false,
            trailing_hyphen_inserted: false,
            has_tab_alignment_lock: false,
        }];
    }

    let mut lines: Vec<BrokenLine> = Vec::new();
    let mut pos = 0usize;
    let total = clusters.len();

    while pos < total {
        let line_idx = lines.len();
        let (slot_x, avail_w) = slot_for(line_idx);
        let line_start = pos;

        // Walk forward accumulating clusters until we hit a hard break or exceed `avail_w`.
        let mut cursor_w = 0.0;
        let mut end = pos;
        let mut hit_hard_break = false;

        while end < total {
            let c = &clusters[end];
            if c.is_hard_break() {
                hit_hard_break = true;
                break;
            }
            let adv = if c.is_soft_hyphen() {
                0.0
            } else {
                c.total_advance_px()
            };
            // Trailing whitespace at the end of a soft-wrapped line is allowed to hang slightly
            // without forcing an earlier break on the preceding word.
            if cursor_w + adv <= avail_w + 1e-6 || (c.is_whitespace() && end > line_start) {
                cursor_w += adv;
                end += 1;
                if c.is_whitespace() && cursor_w > avail_w + 1e-6 {
                    // Space itself reached the margin; break immediately after this space.
                    break;
                }
            } else {
                break;
            }
        }

        if hit_hard_break {
            let mut line_clusters: Vec<ShapedCluster> = clusters[line_start..end]
                .iter()
                .filter(|c| !c.is_soft_hyphen())
                .cloned()
                .collect();
            // Clear kerning/auto-space at line start
            clear_line_start_edge(&mut line_clusters);
            let logical_start = clusters[line_start].logical_start;
            let logical_end = clusters[end].logical_start + clusters[end].char_len;
            let mut bl = BrokenLine {
                line_index: line_idx,
                slot_x,
                available_width_px: avail_w,
                logical_start,
                logical_end,
                clusters: line_clusters,
                trimmed_width_px: 0.0,
                raw_width_px: 0.0,
                break_kind: LineBreakKind::ExplicitBreak,
                condensed: false,
                trailing_hyphen_inserted: false,
                has_tab_alignment_lock: false,
            };
            bl.recompute_widths();
            lines.push(bl);
            pos = end + 1; // Consume the hard break cluster
            continue;
        }

        if end >= total {
            // Reached end of paragraph without overflowing
            let mut line_clusters: Vec<ShapedCluster> = clusters[line_start..total]
                .iter()
                .filter(|c| !c.is_soft_hyphen())
                .cloned()
                .collect();
            clear_line_start_edge(&mut line_clusters);
            let logical_start = clusters[line_start].logical_start;
            let logical_end = clusters[total - 1].logical_start + clusters[total - 1].char_len;
            let mut bl = BrokenLine {
                line_index: line_idx,
                slot_x,
                available_width_px: avail_w,
                logical_start,
                logical_end,
                clusters: line_clusters,
                trimmed_width_px: 0.0,
                raw_width_px: 0.0,
                break_kind: LineBreakKind::EndOfParagraph,
                condensed: false,
                trailing_hyphen_inserted: false,
                has_tab_alignment_lock: false,
            };
            bl.recompute_widths();
            lines.push(bl);
            break;
        }

        // Overflow occurred at `end` (which is < total).
        // First check if pull-in via `ParaShape.condense` (including Kinsoku start-prohibited
        // pull-in) can fit `end + 1`!
        if para_shape.condense > 0 && end > line_start {
            let pull_end = (end + 1).min(total);
            let mut candidate: Vec<ShapedCluster> = clusters[line_start..pull_end]
                .iter()
                .filter(|c| !c.is_soft_hyphen())
                .cloned()
                .collect();
            clear_line_start_edge(&mut candidate);
            let after_pull_ok =
                pull_end >= total || can_break_between(clusters, pull_end, para_shape, kinsoku);
            if after_pull_ok
                && apply_condense_to_clusters(&mut candidate, avail_w, para_shape.condense)
            {
                let break_kind = if pull_end >= total {
                    LineBreakKind::EndOfParagraph
                } else {
                    LineBreakKind::SoftWrap
                };
                let logical_start = clusters[line_start].logical_start;
                let logical_end =
                    clusters[pull_end - 1].logical_start + clusters[pull_end - 1].char_len;
                let mut bl = BrokenLine {
                    line_index: line_idx,
                    slot_x,
                    available_width_px: avail_w,
                    logical_start,
                    logical_end,
                    clusters: candidate,
                    trimmed_width_px: 0.0,
                    raw_width_px: 0.0,
                    break_kind,
                    condensed: true,
                    trailing_hyphen_inserted: false,
                    has_tab_alignment_lock: false,
                };
                bl.recompute_widths();
                lines.push(bl);
                pos = pull_end;
                continue;
            }
        }

        // Find the rightmost valid break index `brk` in `(line_start..=end]`.
        let mut chosen_break: Option<(usize, bool)> = None; // (break_idx, needs_visible_hyphen)
        for cand in (line_start + 1..=end).rev() {
            if can_break_between(clusters, cand, para_shape, kinsoku) {
                let prev = &clusters[cand - 1];
                let needs_hyphen = prev.is_soft_hyphen()
                    || (para_shape.break_latin_word == BreakLatinWord::Hyphenation
                        && is_latin_word_cluster(prev)
                        && is_latin_word_cluster(&clusters[cand]));
                if needs_hyphen {
                    // Verify that appending a visible '-' hyphen fits within `avail_w`
                    let hyphen_w = prev.style.effective_size_px * 0.35 * prev.style.ratio;
                    let used_to_cand: f64 = clusters[line_start..cand]
                        .iter()
                        .filter(|c| !c.is_soft_hyphen())
                        .map(ShapedCluster::total_advance_px)
                        .sum();
                    if used_to_cand + hyphen_w <= avail_w + 1e-6 || cand == line_start + 1 {
                        chosen_break = Some((cand, true));
                        break;
                    }
                } else {
                    chosen_break = Some((cand, false));
                    break;
                }
            }
        }

        // Emergency fallback: if no valid break opportunity fits (e.g., an overlong word
        // wider than the entire line), force-break at `end.max(line_start + 1)` to guarantee
        // strict forward progress and zero infinite loops!
        let (break_idx, needs_hyphen) = match chosen_break {
            Some(found) => found,
            None => (end.max(line_start + 1), false),
        };

        let mut line_clusters: Vec<ShapedCluster> = clusters[line_start..break_idx]
            .iter()
            .filter(|c| !c.is_soft_hyphen())
            .cloned()
            .collect();
        clear_line_start_edge(&mut line_clusters);

        let mut break_kind = LineBreakKind::SoftWrap;
        if needs_hyphen {
            if let Some(template) = clusters[break_idx - 1].clone().into_hyphen_cluster() {
                line_clusters.push(template);
            }
            break_kind = LineBreakKind::HyphenatedWrap;
        }

        let logical_start = clusters[line_start].logical_start;
        let logical_end = clusters[break_idx - 1].logical_start + clusters[break_idx - 1].char_len;
        let mut bl = BrokenLine {
            line_index: line_idx,
            slot_x,
            available_width_px: avail_w,
            logical_start,
            logical_end,
            clusters: line_clusters,
            trimmed_width_px: 0.0,
            raw_width_px: 0.0,
            break_kind,
            condensed: false,
            trailing_hyphen_inserted: needs_hyphen,
            has_tab_alignment_lock: false,
        };
        bl.recompute_widths();
        lines.push(bl);
        pos = break_idx;
    }

    lines
}

impl ShapedCluster {
    fn into_hyphen_cluster(mut self) -> Option<Self> {
        let hyphen_adv = self.style.effective_size_px * 0.35 * self.style.ratio;
        self.text = "-".to_string();
        self.original_text = "-".to_string();
        self.char_len = 0; // Synthetic visual hyphen does not consume logical characters
        self.kind = ClusterKind::Normal;
        self.script = ScriptGroup::Latin;
        self.glyph_advance_px = hyphen_adv;
        self.kerning_px = 0.0;
        self.tracking_px = 0.0;
        self.auto_space_before_px = 0.0;
        self.extra_justify_px = 0.0;
        self.condense_delta_px = 0.0;
        Some(self)
    }
}

fn clear_line_start_edge(clusters: &mut [ShapedCluster]) {
    if let Some(first) = clusters.first_mut() {
        first.kerning_px = 0.0;
        first.auto_space_before_px = 0.0;
    }
}

// ── LINE_SEG Reconciliation vs. Fresh Reflow (Spec §1.9) ────────────────────

/// Per-line reconciled vertical & horizontal anchor geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReconciledLineAnchor {
    pub line_index: usize,
    pub vpos_px: f64,
    pub line_height_px: f64,
    pub text_height_px: f64,
    pub baseline_distance_px: f64,
    pub line_spacing_px: f64,
    pub column_start_x_px: f64,
    pub segment_width_px: f64,
    pub flags: u32,
}

/// Outcome of `reconcile_with_line_segs`.
#[derive(Debug, Clone, PartialEq)]
pub enum LineSegReconcileOutcome {
    /// Precomputed `LINE_SEG` records passed all monotonicity & bounds checks and were reconciled.
    Reconciled { anchors: Vec<ReconciledLineAnchor> },
    /// `LINE_SEG` metadata was absent, edited, or inconsistent; cleanly switched to fresh reflow.
    FreshReflow {
        reason: &'static str,
        anchors: Vec<ReconciledLineAnchor>,
    },
}

/// Validate precomputed HWP `LINE_SEG` records against freshly broken lines and either
/// reconcile Hancom's authoritative `vpos`/`line_height`/`baseline_distance`/`segment_width`
/// or seamlessly fall back to fresh reflow anchors without panicking (Spec §1.9).
pub fn reconcile_with_line_segs(
    broken_lines: &[BrokenLine],
    line_segs: &[LineSeg],
    para_shape: &ParaShape,
    paragraph_modified: bool,
    total_logical_chars: usize,
) -> LineSegReconcileOutcome {
    let fresh = || compute_fresh_reflow_anchors(broken_lines, para_shape);

    if paragraph_modified {
        return LineSegReconcileOutcome::FreshReflow {
            reason: "paragraph modified since parse",
            anchors: fresh(),
        };
    }
    if line_segs.is_empty() {
        return LineSegReconcileOutcome::FreshReflow {
            reason: "no LINE_SEG records present",
            anchors: fresh(),
        };
    }

    // Validate every LineSeg for finite, non-negative bounds and monotonic text/vertical order
    let mut prev_text_pos: Option<u32> = None;
    let mut prev_vpos: Option<i32> = None;
    for (idx, seg) in line_segs.iter().enumerate() {
        if seg.segment_width.raw() <= 0 || seg.line_height.raw() <= 0 {
            return LineSegReconcileOutcome::FreshReflow {
                reason: "non-positive segment_width or line_height in LINE_SEG",
                anchors: fresh(),
            };
        }
        if seg.baseline_distance.raw() < 0
            || seg.baseline_distance.raw() > seg.line_height.raw() * 2
        {
            return LineSegReconcileOutcome::FreshReflow {
                reason: "out-of-range baseline_distance in LINE_SEG",
                anchors: fresh(),
            };
        }
        if total_logical_chars > 0 && (seg.text_start_pos as usize) > total_logical_chars + 16 {
            return LineSegReconcileOutcome::FreshReflow {
                reason: "text_start_pos exceeds paragraph length",
                anchors: fresh(),
            };
        }
        if let Some(pt) = prev_text_pos
            && seg.text_start_pos < pt
        {
            return LineSegReconcileOutcome::FreshReflow {
                reason: "non-monotonic text_start_pos in LINE_SEG",
                anchors: fresh(),
            };
        }
        // Within the same page/column, vpos must be non-decreasing
        if let Some(pv) = prev_vpos
            && !seg.is_page_start()
            && !seg.is_column_start()
            && seg.vpos.raw() < pv
        {
            return LineSegReconcileOutcome::FreshReflow {
                reason: "non-monotonic vpos within column in LINE_SEG",
                anchors: fresh(),
            };
        }
        if idx > 0 && seg.text_start_pos == prev_text_pos.unwrap_or(0) && !seg.is_empty_segment() {
            // Duplicate non-empty start position usually indicates corrupt cache
            return LineSegReconcileOutcome::FreshReflow {
                reason: "duplicate text_start_pos in LINE_SEG",
                anchors: fresh(),
            };
        }
        prev_text_pos = Some(seg.text_start_pos);
        prev_vpos = Some(seg.vpos.raw());
    }

    let anchors = line_segs
        .iter()
        .enumerate()
        .map(|(idx, seg)| ReconciledLineAnchor {
            line_index: idx,
            vpos_px: hwp_to_px(seg.vpos),
            line_height_px: hwp_to_px(seg.line_height),
            text_height_px: hwp_to_px(seg.text_height).max(hwp_to_px(seg.line_height) * 0.7),
            baseline_distance_px: hwp_to_px(seg.baseline_distance),
            line_spacing_px: hwp_to_px(seg.line_spacing),
            column_start_x_px: hwp_to_px(seg.column_start_x),
            segment_width_px: hwp_to_px(seg.segment_width),
            flags: seg.flags,
        })
        .collect();

    LineSegReconcileOutcome::Reconciled { anchors }
}

/// Compute fresh vertical/horizontal line anchors directly from `broken_lines` and `para_shape`.
pub fn compute_fresh_reflow_anchors(
    broken_lines: &[BrokenLine],
    para_shape: &ParaShape,
) -> Vec<ReconciledLineAnchor> {
    let mut anchors = Vec::with_capacity(broken_lines.len());
    let mut y = 0.0;
    let total_lines = broken_lines.len();

    for (idx, line) in broken_lines.iter().enumerate() {
        let max_ascent = line
            .clusters
            .iter()
            .map(ShapedCluster::ascent_px)
            .fold(11.0_f64, f64::max);
        let max_descent = line
            .clusters
            .iter()
            .map(ShapedCluster::descent_px)
            .fold(2.4_f64, f64::max);
        let text_height = (max_ascent + max_descent).max(12.0);
        let (line_height, line_spacing) = match para_shape.line_spacing_kind {
            crate::model::LineSpacingKind::Percent => {
                let pct = f64::from(para_shape.line_spacing_value.max(50)) / 100.0;
                let total_h = text_height * pct;
                (text_height, (total_h - text_height).max(0.0))
            }
            crate::model::LineSpacingKind::Fixed => {
                let fixed =
                    hwp_to_px(crate::units::HwpUnit::new(para_shape.line_spacing_value)).max(4.0);
                (fixed, 0.0)
            }
            crate::model::LineSpacingKind::BetweenLines => {
                let gap =
                    hwp_to_px(crate::units::HwpUnit::new(para_shape.line_spacing_value)).max(0.0);
                (text_height, gap)
            }
            crate::model::LineSpacingKind::AtLeast => {
                let min_h = hwp_to_px(crate::units::HwpUnit::new(para_shape.line_spacing_value))
                    .max(text_height);
                (min_h, 0.0)
            }
        };

        let mut flags = LineSeg::FLAG_PARA_SHAPE_APPLIED;
        if idx == 0 {
            flags |= LineSeg::FLAG_FIRST_LINE_OF_PARA;
        }
        if idx + 1 == total_lines {
            flags |= LineSeg::FLAG_LAST_LINE_OF_PARA;
        }
        if line.trailing_hyphen_inserted {
            flags |= LineSeg::FLAG_AUTO_HYPHEN;
        }

        anchors.push(ReconciledLineAnchor {
            line_index: idx,
            vpos_px: y,
            line_height_px: line_height,
            text_height_px: text_height,
            baseline_distance_px: max_ascent.min(line_height),
            line_spacing_px: line_spacing,
            column_start_x_px: line.slot_x,
            segment_width_px: line.available_width_px,
            flags,
        });
        y += line_height + line_spacing;
    }

    anchors
}
