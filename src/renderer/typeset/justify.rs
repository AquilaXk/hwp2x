//! Hancom Paragraph Alignment & Justification Engine (Spec §1.4).
//!
//! Implements exact positioning for all 6 Hancom alignments:
//! - `Left`, `Center`, `Right`
//! - `Justify` (`양쪽 정렬`): soft-wrapped lines only (never last line / explicit break / tab-locked),
//!   distributing residual slack preferentially across inter-word spaces with smooth CJK/Hangul
//!   inter-character fallback while preserving Latin word integrity under `KeepWord`.
//! - `Distribute` (`배분 정렬`): uniform inter-character distribution across ALL lines including last line.
//! - `DistributeSpace` / `Alignment::DIVIDE` (`나눔 정렬`): inter-word gap distribution across ALL
//!   lines including last line while keeping words intact.

use crate::model::{Alignment, BreakLatinWord, ParaShape, ScriptGroup};
use crate::renderer::typeset::line_break::{BrokenLine, LineBreakKind};
use crate::renderer::typeset::script::ShapedCluster;

/// Positioned cluster coordinate output after line alignment / justification.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedCluster {
    /// Absolute horizontal X offset (relative to container origin, starting at `slot_x` + alignment).
    pub x: f64,
    /// Visual ink width of this cluster (excluding trailing justification gap).
    pub glyph_width_px: f64,
    /// Total advance to the next cluster (`glyph_width_px + tracking + justify_gap`).
    pub advance_px: f64,
    pub cluster_index: usize,
}

/// Complete horizontal alignment & justification result for a single line.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedLineMetrics {
    /// Effective X origin of the first visible glyph on this line.
    pub content_origin_x: f64,
    /// Visual ink span from first visible glyph start to last visible glyph end (excluding trailing soft-wrap spaces).
    pub ink_width_px: f64,
    /// Number of inter-word spaces expanded.
    pub expanded_space_count: usize,
    /// Number of inter-character gaps expanded.
    pub expanded_char_gap_count: usize,
    /// Per-cluster horizontal placement.
    pub positions: Vec<PositionedCluster>,
}

/// Apply Hancom alignment and justification rules to `line` in place (populating
/// `ShapedCluster::extra_justify_px`) and return exact positioned cluster geometry.
pub fn apply_line_alignment(line: &mut BrokenLine, para_shape: &ParaShape) -> AlignedLineMetrics {
    // Reset any prior justification expansion
    for c in &mut line.clusters {
        c.extra_justify_px = 0.0;
    }
    line.recompute_widths();

    let visible_n = line.visible_cluster_count();
    if visible_n == 0 {
        return AlignedLineMetrics {
            content_origin_x: line.slot_x,
            ink_width_px: 0.0,
            expanded_space_count: 0,
            expanded_char_gap_count: 0,
            positions: Vec::new(),
        };
    }

    let slack = (line.available_width_px - line.trimmed_width_px).max(0.0);
    let mut origin_x = line.slot_x;
    let mut expanded_space_count = 0usize;
    let mut expanded_char_gap_count = 0usize;

    match para_shape.alignment {
        Alignment::Left => {
            origin_x = line.slot_x;
        }
        Alignment::Right => {
            origin_x = line.slot_x + slack;
        }
        Alignment::Center => {
            origin_x = line.slot_x + slack * 0.5;
        }
        Alignment::Justify => {
            // Spec §1.4: Justify applies ONLY to soft-wrapped lines (NOT last line, NOT explicit
            // line breaks, NOT tab-aligned lines).
            let eligible = matches!(
                line.break_kind,
                LineBreakKind::SoftWrap | LineBreakKind::HyphenatedWrap
            ) && !line.has_tab_alignment_lock
                && slack > 1e-6;

            if eligible {
                let (sp_n, ch_n) = distribute_justify_slack(
                    &mut line.clusters[..visible_n],
                    slack,
                    para_shape.break_latin_word,
                );
                expanded_space_count = sp_n;
                expanded_char_gap_count = ch_n;
            }
        }
        Alignment::Distribute => {
            // Spec §1.4: Distribute (`배분 정렬`) applies to ALL lines INCLUDING the last line!
            if slack > 1e-6 {
                if visible_n == 1 {
                    // Single character centers cleanly inside available width
                    origin_x = line.slot_x + slack * 0.5;
                } else {
                    let gap_count = visible_n - 1;
                    let extra_per_gap = slack / gap_count as f64;
                    for cluster in &mut line.clusters[..gap_count] {
                        cluster.extra_justify_px += extra_per_gap;
                    }
                    expanded_char_gap_count = gap_count;
                }
            }
        }
        Alignment::DistributeSpace => {
            // Spec §1.4: Divide (`나눔 정렬`) applies to ALL lines INCLUDING the last line,
            // distributing slack strictly across inter-word whitespace gaps while keeping words intact.
            if slack > 1e-6 {
                let space_indices: Vec<usize> = (0..visible_n)
                    .filter(|&i| line.clusters[i].is_whitespace())
                    .collect();
                if !space_indices.is_empty() {
                    let extra_per_space = slack / space_indices.len() as f64;
                    for &idx in &space_indices {
                        line.clusters[idx].extra_justify_px += extra_per_space;
                    }
                    expanded_space_count = space_indices.len();
                }
                // If zero spaces exist on the line, falls back to Left alignment per Spec §1.4.
            }
        }
    }

    line.recompute_widths();

    let mut positions = Vec::with_capacity(line.clusters.len());
    let mut pen_x = origin_x;
    for (idx, c) in line.clusters.iter().enumerate() {
        let start_x = pen_x + c.kerning_px + c.auto_space_before_px;
        let adv = c.total_advance_px();
        positions.push(PositionedCluster {
            x: start_x,
            glyph_width_px: c.glyph_advance_px.max(0.0),
            advance_px: adv,
            cluster_index: idx,
        });
        pen_x += adv;
    }

    let ink_width_px = if visible_n > 0 {
        let first_x = positions[0].x;
        let last_pos = &positions[visible_n - 1];
        ((last_pos.x + last_pos.glyph_width_px) - first_x).max(0.0)
    } else {
        0.0
    };

    AlignedLineMetrics {
        content_origin_x: origin_x,
        ink_width_px,
        expanded_space_count,
        expanded_char_gap_count,
        positions,
    }
}

/// Distribute `slack` across `visible` clusters for Hancom `Justify` (`양쪽 정렬`):
/// 1. Prefer inter-word spaces (`is_whitespace()`). If spaces alone can absorb `slack` within a
///    clean typographic cap (or if there are no CJK inter-char gaps), expand spaces.
/// 2. When spaces are absent or too scarce for CJK/Hangul lines, expand inter-character gaps
///    (skipping inside Latin words when `break_latin_word == KeepWord`, unless no other gaps exist).
fn distribute_justify_slack(
    visible: &mut [ShapedCluster],
    slack: f64,
    break_latin_word: BreakLatinWord,
) -> (usize, usize) {
    let n = visible.len();
    if n <= 1 || slack <= 1e-6 {
        return (0, 0);
    }

    let space_indices: Vec<usize> = (0..n).filter(|&i| visible[i].is_whitespace()).collect();

    // Candidate inter-character expansion boundaries (between cluster `i` and `i + 1`)
    let mut cjk_char_gaps: Vec<usize> = Vec::new();
    let mut fallback_char_gaps: Vec<usize> = Vec::new();
    for i in 0..(n - 1) {
        if visible[i].is_whitespace() || visible[i + 1].is_whitespace() {
            continue;
        }
        let both_latin =
            visible[i].script == ScriptGroup::Latin && visible[i + 1].script == ScriptGroup::Latin;
        if both_latin && break_latin_word == BreakLatinWord::KeepWord {
            fallback_char_gaps.push(i);
        } else {
            cjk_char_gaps.push(i);
        }
    }

    if !space_indices.is_empty() {
        // Compute natural max comfortable expansion for spaces (~2.0x space width) when CJK gaps
        // are available to share excess river-causing slack; if pure Latin/no CJK gaps, spaces absorb 100%.
        let total_space_w: f64 = space_indices
            .iter()
            .map(|&i| visible[i].natural_advance_px().max(2.0))
            .sum();
        let max_pure_space_slack = total_space_w * 2.0;

        if cjk_char_gaps.is_empty() || slack <= max_pure_space_slack {
            let extra = slack / space_indices.len() as f64;
            for &i in &space_indices {
                visible[i].extra_justify_px += extra;
            }
            return (space_indices.len(), 0);
        }

        // Weighted blend: spaces receive weight 3.0, CJK inter-char gaps receive weight 1.0
        let total_weight = (space_indices.len() as f64) * 3.0 + (cjk_char_gaps.len() as f64);
        let unit = slack / total_weight;
        for &i in &space_indices {
            visible[i].extra_justify_px += unit * 3.0;
        }
        for &i in &cjk_char_gaps {
            visible[i].extra_justify_px += unit;
        }
        return (space_indices.len(), cjk_char_gaps.len());
    }

    // Zero spaces on this line: expand CJK/inter-script boundaries first, else all char gaps
    let target_gaps = if !cjk_char_gaps.is_empty() {
        &cjk_char_gaps
    } else {
        &fallback_char_gaps
    };
    if target_gaps.is_empty() {
        return (0, 0);
    }
    let extra = slack / target_gaps.len() as f64;
    for &i in target_gaps {
        visible[i].extra_justify_px += extra;
    }
    (0, target_gaps.len())
}
