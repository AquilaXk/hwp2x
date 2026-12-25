//! Widow/Orphan, `keep_lines_together`, `keep_with_next`, and `page_break_before` Lookahead Solver.
//!
//! Implements Spec §2.2.3 exact pagination lookahead with strict forward-progress invariants so
//! oversized atomic blocks or pathological `keep_with_next` chains taller than a full blank page
//! relax gracefully and NEVER infinite-loop.

use serde::{Deserialize, Serialize};

/// Maximum number of consecutive paragraphs scanned in a `keep_with_next` lookahead chain.
pub const MAX_KEEP_CHAIN: usize = 32;

const LOOKAHEAD_EPS: f64 = 1e-4;

/// Physical geometry of a lookahead pagination candidate block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum LookaheadBlockKind {
    Paragraph {
        /// Visual heights of each line `[0..L]` in pixels.
        line_heights: Vec<f64>,
        /// Effective `space_before` in pixels when NOT collapsed at column top.
        space_before_px: f64,
        /// `space_after` in pixels.
        space_after_px: f64,
    },
    Table {
        header_height_px: f64,
        first_row_height_px: f64,
        total_height_px: f64,
        splittable: bool,
    },
    AtomicObject {
        height_px: f64,
    },
}

/// A single flow candidate inspected by the pagination lookahead buffer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LookaheadCandidate {
    pub para_idx: usize,
    pub kind: LookaheadBlockKind,
    pub widow_orphan: bool,
    pub keep_lines_together: bool,
    pub keep_with_next: bool,
    pub page_break_before: bool,
    pub column_break_before: bool,
}

impl LookaheadCandidate {
    /// Total height of this candidate block when placed as a whole.
    pub fn full_height_px(&self, collapse_space_before: bool) -> f64 {
        match &self.kind {
            LookaheadBlockKind::Paragraph {
                line_heights,
                space_before_px,
                space_after_px,
            } => {
                let sb = if collapse_space_before {
                    0.0
                } else {
                    space_before_px.max(0.0)
                };
                let lines_h: f64 = line_heights.iter().map(|h| h.max(0.0)).sum();
                sb + lines_h + space_after_px.max(0.0)
            }
            LookaheadBlockKind::Table {
                total_height_px, ..
            } => total_height_px.max(0.0),
            LookaheadBlockKind::AtomicObject { height_px } => height_px.max(0.0),
        }
    }

    /// Minimum legal prefix height of this block when acting as the terminal target of a
    /// `keep_with_next` chain (Spec §2.2.3):
    /// - `Paragraph`: full height if `keep_lines_together`, first 2 lines if `widow_orphan && L >= 2`,
    ///   otherwise first 1 line.
    /// - `Table`: `header_height + first_row_height` if splittable, else `total_height`.
    /// - `AtomicObject`: `height_px`.
    pub fn min_first_slice_height_px(&self, collapse_space_before: bool) -> f64 {
        match &self.kind {
            LookaheadBlockKind::Paragraph {
                line_heights,
                space_before_px,
                space_after_px,
            } => {
                let sb = if collapse_space_before {
                    0.0
                } else {
                    space_before_px.max(0.0)
                };
                if line_heights.is_empty() {
                    return sb + space_after_px.max(0.0);
                }
                if self.keep_lines_together {
                    return self.full_height_px(collapse_space_before);
                }
                if self.widow_orphan && line_heights.len() >= 2 {
                    let two_lines = line_heights[0].max(0.0) + line_heights[1].max(0.0);
                    if line_heights.len() == 2 {
                        sb + two_lines + space_after_px.max(0.0)
                    } else {
                        sb + two_lines
                    }
                } else if line_heights.len() == 1 {
                    sb + line_heights[0].max(0.0) + space_after_px.max(0.0)
                } else {
                    sb + line_heights[0].max(0.0)
                }
            }
            LookaheadBlockKind::Table {
                header_height_px,
                first_row_height_px,
                total_height_px,
                splittable,
            } => {
                if *splittable {
                    (header_height_px.max(0.0) + first_row_height_px.max(0.0))
                        .min(total_height_px.max(0.0))
                } else {
                    total_height_px.max(0.0)
                }
            }
            LookaheadBlockKind::AtomicObject { height_px } => height_px.max(0.0),
        }
    }
}

/// Reason why a lookahead solver chose to emit a page or column break before a block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BreakReason {
    ExplicitPageBreak,
    ExplicitColumnBreak,
    KeepLinesTogether,
    WidowOrphanGuard,
    KeepWithNextChain {
        chain_len: usize,
        chain_min_height_px: f64,
    },
    InsufficientHeight,
}

/// Outcome of evaluating a candidate block against the remaining height in the current column/page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SplitDecision {
    /// Entire block fits cleanly in the current column/page.
    FitAll,
    /// Split paragraph placing leading `0..k` visual lines on the current page and deferring `k..L`.
    SplitAfterLines(usize),
    /// Emit a break before this block so it starts cleanly in the next column/page.
    BreakBefore {
        reason: BreakReason,
        /// `true` if a full page break is required (rather than merely advancing to the next column).
        force_page_break: bool,
    },
}

/// Result of evaluating a `keep_with_next` chain starting at `start_idx`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeepChainEvaluation {
    /// Number of blocks in the cohesive chain (at least `1`).
    pub chain_len: usize,
    /// Minimum cohesive height required to start the chain cleanly (px).
    pub chain_min_height_px: f64,
    /// `true` if the full chain exceeded a blank column and had to be relaxed for forward progress.
    pub relaxed_oversized: bool,
    /// Recommended break before `start_idx`, if any.
    pub break_before: Option<BreakReason>,
}

/// Exact widow/orphan and `keep_lines_together` line-level split solver for a single paragraph
/// (Spec §2.2.3).
///
/// Guarantees:
/// - If `keep_lines_together` and `!is_at_column_top` and paragraph overflows -> `BreakBefore`.
/// - If `keep_lines_together` and `is_at_column_top` and paragraph overflows -> relaxes to line split
///   (guaranteed forward progress).
/// - If `widow_orphan`:
///   - Orphan guard (`k == 1` with `L >= 2`): pushes entire paragraph to next column/page unless
///     `is_at_column_top` (where 1 line is placed for progress).
///   - Widow guard (`L - k == 1`):
///     - For `L >= 4`: pulls cut back from `k` to `k - 1` (leaving `>= 2` lines here and `2` on next).
///     - For `L == 2 || L == 3`: cannot split into `>= 2` and `>= 2`, so moves atomically unless
///       `is_at_column_top`.
#[allow(clippy::too_many_arguments)]
pub fn solve_paragraph_split(
    line_heights: &[f64],
    space_before_px: f64,
    space_after_px: f64,
    available_height_px: f64,
    full_column_height_px: f64,
    is_at_column_top: bool,
    widow_orphan: bool,
    keep_lines_together: bool,
) -> SplitDecision {
    let total_lines = line_heights.len();
    let sb = space_before_px.max(0.0);
    let sa = space_after_px.max(0.0);
    let lines_sum: f64 = line_heights.iter().map(|h| h.max(0.0)).sum();
    let total_h = sb + lines_sum + sa;

    if total_lines == 0 || total_h <= available_height_px + LOOKAHEAD_EPS {
        return SplitDecision::FitAll;
    }

    // 1. Atomic paragraph (`keep_lines_together`); relaxes to line splitting when at column top.
    if keep_lines_together && !is_at_column_top {
        return SplitDecision::BreakBefore {
            reason: BreakReason::KeepLinesTogether,
            force_page_break: false,
        };
    }

    // 2. Determine how many leading lines `k` fit in `available_height_px`.
    let mut acc = sb;
    let mut fit_k = 0usize;
    for (i, &lh) in line_heights.iter().enumerate() {
        let h = lh.max(0.0);
        let trailing = if i + 1 == total_lines { sa } else { 0.0 };
        if acc + h + trailing <= available_height_px + LOOKAHEAD_EPS {
            acc += h;
            fit_k += 1;
        } else {
            break;
        }
    }

    if fit_k >= total_lines {
        return SplitDecision::FitAll;
    }

    // Zero lines fit.
    if fit_k == 0 {
        if !is_at_column_top {
            return SplitDecision::BreakBefore {
                reason: BreakReason::InsufficientHeight,
                force_page_break: false,
            };
        }
        // Forward-progress invariant at top of a blank column: always emit at least line 0.
        return SplitDecision::SplitAfterLines(1);
    }

    // 3. Widow / Orphan guard (only active when not forced to relax a >full-column keep_lines_together?
    //    Wait: even when relaxed at column top, widow_orphan pullback when L >= 4 still applies cleanly!)
    if widow_orphan && !(keep_lines_together && is_at_column_top && total_h > full_column_height_px)
    {
        // Orphan guard: never leave 1 lone line at bottom of a column/page.
        if fit_k == 1 {
            if !is_at_column_top {
                return SplitDecision::BreakBefore {
                    reason: BreakReason::WidowOrphanGuard,
                    force_page_break: false,
                };
            }
            return SplitDecision::SplitAfterLines(1);
        }

        // Widow guard: never leave 1 lone line at top of the next column/page.
        if total_lines - fit_k == 1 {
            if total_lines >= 4 {
                // Pull back by 1 line: `fit_k - 1 >= 2` stay here, `2` move to next page.
                return SplitDecision::SplitAfterLines(fit_k - 1);
            }
            // For L == 2 or L == 3, cannot split into (>= 2, >= 2): move whole paragraph if possible.
            if !is_at_column_top {
                return SplitDecision::BreakBefore {
                    reason: BreakReason::WidowOrphanGuard,
                    force_page_break: false,
                };
            }
            return SplitDecision::SplitAfterLines(fit_k);
        }
    }

    SplitDecision::SplitAfterLines(fit_k)
}

/// Evaluate a `keep_with_next` lookahead chain starting at `candidates[start_idx]` (Spec §2.2.3).
///
/// Scans forward while `keep_with_next == true` (capped at [`MAX_KEEP_CHAIN`]), summing full
/// heights of lead-in headings plus the minimum legal first slice of the terminal target block.
///
/// **Infinite-loop guarantee**:
/// - When `is_at_column_top == true`, NEVER emits a break before `start_idx` even if the chain
///   exceeds `full_column_height_px`; instead marks `relaxed_oversized = true` so pagination always
///   advances.
/// - When `!is_at_column_top` and the full chain exceeds `full_column_height_px`, relaxes the chain
///   tailward down to the longest prefix `>= 2` blocks that fits in a blank column so headings still
///   stay glued to their immediate follower without oscillating across pages.
pub fn evaluate_keep_with_next_chain(
    candidates: &[LookaheadCandidate],
    start_idx: usize,
    available_height_px: f64,
    full_column_height_px: f64,
    is_at_column_top: bool,
    collapse_top_space_before: bool,
) -> KeepChainEvaluation {
    if start_idx >= candidates.len() {
        return KeepChainEvaluation {
            chain_len: 0,
            chain_min_height_px: 0.0,
            relaxed_oversized: false,
            break_before: None,
        };
    }

    let first = &candidates[start_idx];
    if !first.keep_with_next || start_idx + 1 >= candidates.len() {
        return KeepChainEvaluation {
            chain_len: 1,
            chain_min_height_px: first.min_first_slice_height_px(collapse_top_space_before),
            relaxed_oversized: false,
            break_before: None,
        };
    }

    // Collect maximal chain indices `start_idx..=end_idx` (capped at `MAX_KEEP_CHAIN`).
    let mut end_idx = start_idx;
    while end_idx + 1 < candidates.len() && (end_idx - start_idx + 1) < MAX_KEEP_CHAIN {
        let next = &candidates[end_idx + 1];
        if next.page_break_before || next.column_break_before {
            break;
        }
        end_idx += 1;
        if !next.keep_with_next {
            break;
        }
    }

    if end_idx == start_idx {
        return KeepChainEvaluation {
            chain_len: 1,
            chain_min_height_px: first.min_first_slice_height_px(collapse_top_space_before),
            relaxed_oversized: false,
            break_before: None,
        };
    }

    // Helper: compute cohesive height of `start_idx..=tail` (full heights for `start_idx..tail` +
    // min first slice of `tail`).
    let chain_height = |tail: usize, collapse_first: bool| -> f64 {
        let mut h = 0.0f64;
        for (m, cand) in candidates.iter().enumerate().take(tail).skip(start_idx) {
            h += cand.full_height_px(collapse_first && m == start_idx);
        }
        h += candidates[tail].min_first_slice_height_px(false);
        h
    };

    let full_chain_h = chain_height(end_idx, collapse_top_space_before);
    let full_chain_len = end_idx - start_idx + 1;

    // Fits comfortably in the remaining column height!
    if full_chain_h <= available_height_px + LOOKAHEAD_EPS {
        return KeepChainEvaluation {
            chain_len: full_chain_len,
            chain_min_height_px: full_chain_h,
            relaxed_oversized: false,
            break_before: None,
        };
    }

    // At top of a blank column: cannot improve by breaking before `start_idx` — relax gracefully!
    if is_at_column_top {
        return KeepChainEvaluation {
            chain_len: full_chain_len,
            chain_min_height_px: full_chain_h,
            relaxed_oversized: full_chain_h > full_column_height_px + LOOKAHEAD_EPS,
            break_before: None,
        };
    }

    // Not at column top and chain overflows remaining space.
    // Check whether the full chain fits on a fresh blank column (with top-of-page collapse if enabled).
    let fresh_full_h = chain_height(end_idx, collapse_top_space_before);
    if fresh_full_h <= full_column_height_px + LOOKAHEAD_EPS {
        return KeepChainEvaluation {
            chain_len: full_chain_len,
            chain_min_height_px: full_chain_h,
            relaxed_oversized: false,
            break_before: Some(BreakReason::KeepWithNextChain {
                chain_len: full_chain_len,
                chain_min_height_px: full_chain_h,
            }),
        };
    }

    // Chain exceeds a full blank column! Relax tailward to find the longest cohesive prefix
    // `start_idx..=r` (`r > start_idx`) that WOULD fit on a blank column.
    for r in ((start_idx + 1)..end_idx).rev() {
        let sub_h = chain_height(r, collapse_top_space_before);
        if sub_h <= full_column_height_px + LOOKAHEAD_EPS {
            let sub_len = r - start_idx + 1;
            if sub_h > available_height_px + LOOKAHEAD_EPS {
                return KeepChainEvaluation {
                    chain_len: sub_len,
                    chain_min_height_px: sub_h,
                    relaxed_oversized: true,
                    break_before: Some(BreakReason::KeepWithNextChain {
                        chain_len: sub_len,
                        chain_min_height_px: sub_h,
                    }),
                };
            }
            return KeepChainEvaluation {
                chain_len: sub_len,
                chain_min_height_px: sub_h,
                relaxed_oversized: true,
                break_before: None,
            };
        }
    }

    // Even the 2-block pair `(start_idx, start_idx + 1)` exceeds a full blank column:
    // relax the chain completely so `start_idx` flows normally without spurious blank gaps.
    KeepChainEvaluation {
        chain_len: full_chain_len,
        chain_min_height_px: full_chain_h,
        relaxed_oversized: true,
        break_before: None,
    }
}

/// Unified lookahead placement decision for `candidates[idx]` combining:
/// 1. Explicit `page_break_before` / `column_break_before`
/// 2. `keep_with_next` chain evaluation (with infinite-loop protection)
/// 3. `keep_lines_together` & `widow_orphan` line-level splitting
pub fn decide_block_placement(
    candidates: &[LookaheadCandidate],
    idx: usize,
    available_height_px: f64,
    full_column_height_px: f64,
    is_at_column_top: bool,
    collapse_top_space_before: bool,
) -> (SplitDecision, Option<KeepChainEvaluation>) {
    let Some(cand) = candidates.get(idx) else {
        return (SplitDecision::FitAll, None);
    };

    // 1. Explicit breaks
    if cand.page_break_before && !is_at_column_top {
        return (
            SplitDecision::BreakBefore {
                reason: BreakReason::ExplicitPageBreak,
                force_page_break: true,
            },
            None,
        );
    }
    if cand.column_break_before && !is_at_column_top {
        return (
            SplitDecision::BreakBefore {
                reason: BreakReason::ExplicitColumnBreak,
                force_page_break: false,
            },
            None,
        );
    }

    // 2. `keep_with_next` lookahead chain
    let chain_eval = if cand.keep_with_next {
        let eval = evaluate_keep_with_next_chain(
            candidates,
            idx,
            available_height_px,
            full_column_height_px,
            is_at_column_top,
            collapse_top_space_before,
        );
        if let Some(reason) = eval.break_before {
            return (
                SplitDecision::BreakBefore {
                    reason,
                    force_page_break: false,
                },
                Some(eval),
            );
        }
        Some(eval)
    } else {
        None
    };

    // 3. Block-local fit / split
    let decision = match &cand.kind {
        LookaheadBlockKind::Paragraph {
            line_heights,
            space_before_px,
            space_after_px,
        } => {
            let sb = if is_at_column_top && collapse_top_space_before {
                0.0
            } else {
                *space_before_px
            };
            solve_paragraph_split(
                line_heights,
                sb,
                *space_after_px,
                available_height_px,
                full_column_height_px,
                is_at_column_top,
                cand.widow_orphan,
                cand.keep_lines_together,
            )
        }
        LookaheadBlockKind::Table {
            header_height_px,
            first_row_height_px,
            total_height_px,
            splittable,
        } => {
            let fits_whole_or_head = *total_height_px <= available_height_px + LOOKAHEAD_EPS
                || (*splittable
                    && (*header_height_px + *first_row_height_px)
                        <= available_height_px + LOOKAHEAD_EPS);
            if fits_whole_or_head || is_at_column_top {
                SplitDecision::FitAll
            } else {
                SplitDecision::BreakBefore {
                    reason: BreakReason::InsufficientHeight,
                    force_page_break: false,
                }
            }
        }
        LookaheadBlockKind::AtomicObject { height_px } => {
            if *height_px <= available_height_px + LOOKAHEAD_EPS || is_at_column_top {
                SplitDecision::FitAll
            } else {
                SplitDecision::BreakBefore {
                    reason: BreakReason::InsufficientHeight,
                    force_page_break: false,
                }
            }
        }
    };

    (decision, chain_eval)
}
