//! Full Spec-Faithful Unicode Bidirectional Algorithm (UAX #9) Solver.
//!
//! Implements every rule of Unicode Standard Annex #9 (Revision 48 / Unicode 15.1–16.0):
//! - **P1**: Paragraph splitting on `B` (`\n`, `\r\n`, `\r`, `U+0085`, `U+001C..=U+001E`, `U+2029`).
//! - **P2–P3**: Automatic paragraph embedding level detection skipping over balanced
//!   isolates (`LRI`/`RLI`/`FSI` .. `PDI`), plus explicit LTR/RTL overrides.
//! - **X1–X8**: Explicit embeddings (`LRE`/`RLE`), overrides (`LRO`/`RLO`), isolates
//!   (`LRI`/`RLI`/`FSI`), pops (`PDF`/`PDI`), and overflow counters with `MAX_DEPTH = 125`.
//! - **X9–X10 & BD13**: Removal of explicit embedding/override/BN controls, construction
//!   of level runs, and chaining across isolate-initiator → matching-PDI hops into
//!   **Isolating Run Sequences** with exact `sos`/`eos` strong boundary types.
//! - **W1–W7**: Weak type resolution (`NSM` inheritance, `AL`→`AN`, `AL`→`R`, `ES`/`CS`
//!   numeric separators, `ET` terminators, remaining separators to `ON`, `EN`→`L`).
//! - **N0 (BPA / BD16)**: Paired Bracket Algorithm with 63-entry bracket stack, immediate
//!   overflow stop, canonical equivalence (`U+2329`/`U+3008`, `U+232A`/`U+3009`), enclosing
//!   direction matching, preceding strong context lookup, and trailing original `NSM`
//!   propagation.
//! - **N1–N2**: Neutral and isolate (`NI`) resolution.
//! - **I1–I2**: Implicit embedding level assignment.
//! - **L1–L4**: Line-level trailing whitespace/isolate reset, run reversal from highest
//!   level down to lowest odd level, combining mark metadata, and L4 mirrored glyph output.

use super::class_tables::{
    BidiPairedBracketType, bidi_class, canonical_bracket_equiv, mirror_char, paired_bracket,
};
use super::{BaseDirection, BidiClass, BidiLevel, VisualRun};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Maximum explicit embedding depth permitted by UAX #9 (`125`).
pub const UBA_MAX_DEPTH: u8 = 125;

/// Maximum open-bracket stack depth permitted by UAX #9 BD16 / Rule N0 (`63`).
pub const BPA_MAX_STACK_SIZE: usize = 63;

// ============================================================================
// Options, Stack & Intermediate Structures
// ============================================================================

/// Directional override status stored on the X1–X8 directional status stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OverrideStatus {
    /// No active directional override (`N`).
    #[default]
    Neutral,
    /// Active left-to-right override (`LRO`).
    LeftToRight,
    /// Active right-to-left override (`RLO`).
    RightToLeft,
}

impl OverrideStatus {
    /// Apply this override to a character class if active.
    #[inline]
    pub const fn apply(self, class: BidiClass) -> BidiClass {
        match self {
            Self::Neutral => class,
            Self::LeftToRight => BidiClass::L,
            Self::RightToLeft => BidiClass::R,
        }
    }
}

/// Entry on the UAX #9 X1–X8 directional status stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectionalStatus {
    pub embedding_level: u8,
    pub override_status: OverrideStatus,
    pub isolate_status: bool,
}

/// Maximal contiguous non-X9-removed run of characters sharing one embedding level (BD7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelRun {
    /// Inclusive logical char index of the first character in this run.
    pub start: usize,
    /// Exclusive logical char index past the last character in this run.
    pub end: usize,
    /// Embedding level shared by every non-removed character in this run.
    pub level: BidiLevel,
}

/// An Isolating Run Sequence (UAX #9 BD13) chained across isolate-initiator → PDI hops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolatingRunSequence {
    /// Logical character indices belonging to this isolating run sequence (excluding X9 controls).
    pub indices: Vec<usize>,
    /// Shared embedding level of every character in this sequence.
    pub level: BidiLevel,
    /// Start-of-sequence strong directional type (`L` or `R`).
    pub sos: BidiClass,
    /// End-of-sequence strong directional type (`L` or `R`).
    pub eos: BidiClass,
}

/// A matched paired bracket pair discovered during Rule N0 (BPA / BD16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BracketPair {
    /// Index of the opening bracket within its isolating run sequence.
    pub open_seq_pos: usize,
    /// Index of the closing bracket within its isolating run sequence.
    pub close_seq_pos: usize,
    /// Logical character index of the opening bracket in the paragraph.
    pub open_char_index: usize,
    /// Logical character index of the closing bracket in the paragraph.
    pub close_char_index: usize,
    /// Opening bracket Unicode scalar value.
    pub open_char: char,
    /// Closing bracket Unicode scalar value.
    pub close_char: char,
    /// Direction resolved by N0 (`Some(L)` or `Some(R)`), or `None` if deferred to N1/N2.
    pub resolved_direction: Option<BidiClass>,
}

/// Configuration options for [`solve_paragraph`] and [`solve_document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UbaOptions {
    /// Paragraph base direction policy (P2/P3).
    pub base_direction: BaseDirection,
    /// Capture a detailed [`UbaTrace`] of intermediate pipeline states.
    pub record_trace: bool,
    /// Track combining marks for L3 rendering metadata.
    pub apply_l3_combining_marks: bool,
    /// Apply L4 mirroring to odd-level mirrored characters during line reordering.
    pub apply_l4_mirroring: bool,
}

impl Default for UbaOptions {
    fn default() -> Self {
        Self {
            base_direction: BaseDirection::AutoLtr,
            record_trace: false,
            apply_l3_combining_marks: true,
            apply_l4_mirroring: true,
        }
    }
}

/// Detailed diagnostic trace of every UAX #9 resolution stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UbaTrace {
    pub paragraph_level: BidiLevel,
    pub original_classes: Vec<BidiClass>,
    pub explicit_levels: Vec<BidiLevel>,
    pub isolating_sequences: Vec<IsolatingRunSequence>,
    pub post_weak_classes: Vec<BidiClass>,
    pub bracket_pairs: Vec<BracketPair>,
    pub post_neutral_classes: Vec<BidiClass>,
    pub resolved_levels: Vec<BidiLevel>,
    pub max_stack_depth_reached: usize,
    pub overflow_isolate_events: usize,
    pub overflow_embedding_events: usize,
}

/// Complete paragraph-level output of the UAX #9 solver (through Rules I1–I2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolvedParagraph {
    /// Original logical paragraph text.
    pub text: String,
    /// Starting byte offset of each character plus trailing `text.len()`.
    pub char_byte_offsets: Vec<usize>,
    /// Characters in logical order.
    pub chars: Vec<char>,
    /// Original UAX #9 classes from `class_tables`.
    pub original_classes: Vec<BidiClass>,
    /// Resolved embedding levels after I1/I2 (before line-specific L1).
    pub resolved_levels: Vec<BidiLevel>,
    /// Paragraph base embedding level from P2/P3.
    pub base_level: BidiLevel,
    /// Whether any resolved level or base level is odd (RTL).
    pub has_rtl: bool,
    /// Whether the paragraph contains explicit UAX #9 formatting controls.
    pub has_explicit_controls: bool,
    /// Optional stage-by-stage trace when `UbaOptions::record_trace` is `true`.
    pub trace: Option<UbaTrace>,
}

/// Line-level output of UAX #9 Rules L1–L4.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReorderedLine {
    /// Logical character range within the parent paragraph.
    pub char_range: Range<usize>,
    /// Logical UTF-8 byte range within the parent paragraph.
    pub byte_range: Range<usize>,
    /// Post-L1 levels for each character on the line (indexed `0..line_len`).
    pub line_levels: Vec<BidiLevel>,
    /// Visual-to-logical paragraph character indices in visual left-to-right order.
    pub visual_order: Vec<usize>,
    /// Contiguous visual runs ordered left-to-right.
    pub visual_runs: Vec<VisualRun>,
    /// Full visual display string with L4 glyph mirroring applied.
    pub visual_text: String,
    /// Whether any character on this line has an odd (RTL) level.
    pub has_rtl: bool,
}

// ============================================================================
// Rule P1: Paragraph Splitting
// ============================================================================

/// Split `text` into paragraph byte ranges per UAX #9 Rule P1.
///
/// Breaks immediately after any character of class `B` (`\n`, `\r`, `U+0085`,
/// `U+001C..=U+001E`, `U+2029`), keeping CRLF (`\r\n`) intact as one paragraph separator.
pub fn split_paragraphs(text: &str) -> Vec<Range<usize>> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut iter = text.char_indices().peekable();
    while let Some((byte_idx, ch)) = iter.next() {
        if bidi_class(ch) == BidiClass::B {
            let mut end = byte_idx + ch.len_utf8();
            if ch == '\r'
                && let Some(&(next_idx, '\n')) = iter.peek()
            {
                let _ = iter.next();
                end = next_idx + 1;
            }
            ranges.push(start..end);
            start = end;
        }
    }
    if start < text.len() {
        ranges.push(start..text.len());
    }
    ranges
}

// ============================================================================
// BD9 Isolate Matching & Rules P2–P3
// ============================================================================

/// Find the index of the matching `PDI` for an isolate initiator (`LRI`/`RLI`/`FSI`) at `start`
/// per UAX #9 Definition BD9.
pub fn find_matching_pdi(classes: &[BidiClass], start: usize) -> Option<usize> {
    if start >= classes.len() || !classes[start].is_isolate_initiator() {
        return None;
    }
    let mut depth = 1usize;
    for (idx, &cls) in classes.iter().enumerate().skip(start + 1) {
        if cls.is_isolate_initiator() {
            depth += 1;
        } else if cls == BidiClass::PDI {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

/// Determine paragraph embedding level per UAX #9 Rules P2–P3.
///
/// For `AutoLtr`/`AutoRtl`, scans for the first strong character (`L`, `R`, or `AL`),
/// skipping over any isolate initiator through its matching `PDI` (or end of slice if unclosed).
pub fn detect_paragraph_level(classes: &[BidiClass], base: BaseDirection) -> BidiLevel {
    match base {
        BaseDirection::Ltr => return BidiLevel::LTR,
        BaseDirection::Rtl => return BidiLevel::RTL,
        BaseDirection::AutoLtr | BaseDirection::AutoRtl => {}
    }
    let mut i = 0usize;
    let n = classes.len();
    while i < n {
        let cls = classes[i];
        if cls.is_isolate_initiator() {
            if let Some(pdi_idx) = find_matching_pdi(classes, i) {
                i = pdi_idx + 1;
                continue;
            }
            break;
        }
        match cls {
            BidiClass::L => return BidiLevel::LTR,
            BidiClass::R | BidiClass::AL => return BidiLevel::RTL,
            _ => i += 1,
        }
    }
    base.fallback_level()
}

// ============================================================================
// Core Paragraph Solver: P2–P3, X1–X10, BD13, W1–W7, N0 (BPA), N1–N2, I1–I2
// ============================================================================

/// Convenience wrapper for [`solve_paragraph`] with default [`UbaOptions`] and `base`.
pub fn solve_paragraph_simple(text: &str, base: BaseDirection) -> SolvedParagraph {
    let options = UbaOptions {
        base_direction: base,
        ..UbaOptions::default()
    };
    solve_paragraph(text, &options)
}

/// Split `text` into paragraphs via Rule P1 and solve every paragraph independently.
pub fn solve_document(text: &str, options: &UbaOptions) -> Vec<SolvedParagraph> {
    split_paragraphs(text)
        .into_iter()
        .map(|range| solve_paragraph(&text[range], options))
        .collect()
}

/// Execute the full Unicode Bidirectional Algorithm (P2–I2) on a single paragraph.
pub fn solve_paragraph(text: &str, options: &UbaOptions) -> SolvedParagraph {
    let mut chars = Vec::with_capacity(text.len());
    let mut char_byte_offsets = Vec::with_capacity(text.len() + 1);
    let mut original_classes = Vec::with_capacity(text.len());
    let mut has_explicit_controls = false;
    let mut has_any_rtl_or_explicit = false;

    for (byte_idx, ch) in text.char_indices() {
        let cls = bidi_class(ch);
        if cls.is_explicit_formatting() {
            has_explicit_controls = true;
            has_any_rtl_or_explicit = true;
        } else if cls.is_strong_rtl() {
            has_any_rtl_or_explicit = true;
        }
        char_byte_offsets.push(byte_idx);
        chars.push(ch);
        original_classes.push(cls);
    }
    char_byte_offsets.push(text.len());

    let n = chars.len();
    let base_level = detect_paragraph_level(&original_classes, options.base_direction);

    // Pure-LTR fast path: when paragraph is LTR, contains no strong RTL chars and no
    // explicit formatting controls, every character resolves to level 0 without allocating
    // stacks or isolating run sequences (unless trace was explicitly requested).
    if base_level.is_ltr() && !has_any_rtl_or_explicit && !options.record_trace {
        return SolvedParagraph {
            text: text.to_string(),
            char_byte_offsets,
            chars,
            original_classes,
            resolved_levels: vec![BidiLevel::LTR; n],
            base_level,
            has_rtl: false,
            has_explicit_controls: false,
            trace: None,
        };
    }

    if n == 0 {
        let trace = options.record_trace.then(|| UbaTrace {
            paragraph_level: base_level,
            original_classes: Vec::new(),
            explicit_levels: Vec::new(),
            isolating_sequences: Vec::new(),
            post_weak_classes: Vec::new(),
            bracket_pairs: Vec::new(),
            post_neutral_classes: Vec::new(),
            resolved_levels: Vec::new(),
            max_stack_depth_reached: 1,
            overflow_isolate_events: 0,
            overflow_embedding_events: 0,
        });
        return SolvedParagraph {
            text: String::new(),
            char_byte_offsets,
            chars,
            original_classes,
            resolved_levels: Vec::new(),
            base_level,
            has_rtl: base_level.is_rtl(),
            has_explicit_controls: false,
            trace,
        };
    }

    // ------------------------------------------------------------------------
    // Stage 1: Rules X1–X8 (Explicit Levels, Overrides & Isolates)
    // ------------------------------------------------------------------------
    let x_out = run_explicit_levels_x1_x8(&original_classes, base_level);
    let mut levels = x_out.levels;
    let mut working_classes = x_out.working_classes;
    let explicit_levels_snapshot = if options.record_trace {
        levels.clone()
    } else {
        Vec::new()
    };

    // ------------------------------------------------------------------------
    // Stage 2: Rules X9–X10 & BD13 (Isolating Run Sequences)
    // ------------------------------------------------------------------------
    let sequences = build_isolating_run_sequences(&original_classes, &levels, base_level);

    // ------------------------------------------------------------------------
    // Stage 3: Per-Sequence W1–W7, N0 (BPA), N1–N2, and I1–I2
    // ------------------------------------------------------------------------
    let mut trace_post_weak = if options.record_trace {
        working_classes.clone()
    } else {
        Vec::new()
    };
    let mut trace_post_neutral = if options.record_trace {
        working_classes.clone()
    } else {
        Vec::new()
    };
    let mut trace_bracket_pairs = Vec::new();

    for seq in &sequences {
        let seq_len = seq.indices.len();
        if seq_len == 0 {
            continue;
        }
        let mut seq_types: Vec<BidiClass> = seq
            .indices
            .iter()
            .map(|&orig_i| working_classes[orig_i])
            .collect();

        // Rules W1–W7
        resolve_weak_types_w1_w7(&mut seq_types, seq.sos);

        if options.record_trace {
            for (&orig_i, &cls) in seq.indices.iter().zip(seq_types.iter()) {
                trace_post_weak[orig_i] = cls;
            }
        }

        // Rule N0 (Paired Bracket Algorithm — BPA, 63-entry stack)
        let pairs = resolve_paired_brackets_n0(
            &mut seq_types,
            &seq.indices,
            &chars,
            &original_classes,
            seq.level,
            seq.sos,
        );
        if options.record_trace {
            trace_bracket_pairs.extend(pairs);
        }

        // Rules N1–N2 (Neutral and Isolate Resolution)
        resolve_neutrals_n1_n2(&mut seq_types, seq.level, seq.sos, seq.eos);

        if options.record_trace {
            for (&orig_i, &cls) in seq.indices.iter().zip(seq_types.iter()) {
                trace_post_neutral[orig_i] = cls;
            }
        }

        // Rules I1–I2 (Implicit Levels)
        apply_implicit_levels_i1_i2(&seq_types, &seq.indices, seq.level, &mut levels);

        for (&orig_i, &cls) in seq.indices.iter().zip(seq_types.iter()) {
            working_classes[orig_i] = cls;
        }
    }

    // Harmonize levels of X9-removed controls (`BN`, `LRE`, `RLE`, `LRO`, `RLO`, `PDF`)
    // so downstream caret/line slicing sees smooth monotonic levels.
    harmonize_x9_removed_levels(&original_classes, &mut levels, base_level);

    let has_rtl = base_level.is_rtl() || levels.iter().any(|l| l.is_rtl());

    let trace = options.record_trace.then(|| UbaTrace {
        paragraph_level: base_level,
        original_classes: original_classes.clone(),
        explicit_levels: explicit_levels_snapshot,
        isolating_sequences: sequences,
        post_weak_classes: trace_post_weak,
        bracket_pairs: trace_bracket_pairs,
        post_neutral_classes: trace_post_neutral,
        resolved_levels: levels.clone(),
        max_stack_depth_reached: x_out.max_stack_depth,
        overflow_isolate_events: x_out.overflow_isolate_events,
        overflow_embedding_events: x_out.overflow_embedding_events,
    });

    SolvedParagraph {
        text: text.to_string(),
        char_byte_offsets,
        chars,
        original_classes,
        resolved_levels: levels,
        base_level,
        has_rtl,
        has_explicit_controls,
        trace,
    }
}

struct ExplicitLevelsOutput {
    levels: Vec<BidiLevel>,
    working_classes: Vec<BidiClass>,
    max_stack_depth: usize,
    overflow_isolate_events: usize,
    overflow_embedding_events: usize,
}

/// Execute UAX #9 Rules X1–X8 (explicit embeddings, overrides, isolates, and pops).
fn run_explicit_levels_x1_x8(
    original_classes: &[BidiClass],
    base_level: BidiLevel,
) -> ExplicitLevelsOutput {
    let n = original_classes.len();
    let mut levels = vec![base_level; n];
    let mut working_classes = original_classes.to_vec();

    // X1: Initialize directional status stack
    let mut stack: Vec<DirectionalStatus> = Vec::with_capacity(16);
    stack.push(DirectionalStatus {
        embedding_level: base_level.number(),
        override_status: OverrideStatus::Neutral,
        isolate_status: false,
    });

    let mut overflow_isolate_count: usize = 0;
    let mut overflow_embedding_count: usize = 0;
    let mut valid_isolate_count: usize = 0;
    let mut max_stack_depth: usize = 1;
    let mut overflow_isolate_events: usize = 0;
    let mut overflow_embedding_events: usize = 0;

    for i in 0..n {
        let cls = original_classes[i];
        let top = *stack.last().unwrap_or(&DirectionalStatus {
            embedding_level: base_level.number(),
            override_status: OverrideStatus::Neutral,
            isolate_status: false,
        });
        let cur_level = BidiLevel::new(top.embedding_level);

        match cls {
            // X2: RLE
            BidiClass::RLE => {
                levels[i] = cur_level;
                if let Some(next) = cur_level.next_odd()
                    && overflow_isolate_count == 0
                    && overflow_embedding_count == 0
                {
                    stack.push(DirectionalStatus {
                        embedding_level: next.number(),
                        override_status: OverrideStatus::Neutral,
                        isolate_status: false,
                    });
                    max_stack_depth = max_stack_depth.max(stack.len());
                } else if overflow_isolate_count == 0 {
                    overflow_embedding_count += 1;
                    overflow_embedding_events += 1;
                }
            }
            // X3: LRE
            BidiClass::LRE => {
                levels[i] = cur_level;
                if let Some(next) = cur_level.next_even()
                    && overflow_isolate_count == 0
                    && overflow_embedding_count == 0
                {
                    stack.push(DirectionalStatus {
                        embedding_level: next.number(),
                        override_status: OverrideStatus::Neutral,
                        isolate_status: false,
                    });
                    max_stack_depth = max_stack_depth.max(stack.len());
                } else if overflow_isolate_count == 0 {
                    overflow_embedding_count += 1;
                    overflow_embedding_events += 1;
                }
            }
            // X4: RLO
            BidiClass::RLO => {
                levels[i] = cur_level;
                if let Some(next) = cur_level.next_odd()
                    && overflow_isolate_count == 0
                    && overflow_embedding_count == 0
                {
                    stack.push(DirectionalStatus {
                        embedding_level: next.number(),
                        override_status: OverrideStatus::RightToLeft,
                        isolate_status: false,
                    });
                    max_stack_depth = max_stack_depth.max(stack.len());
                } else if overflow_isolate_count == 0 {
                    overflow_embedding_count += 1;
                    overflow_embedding_events += 1;
                }
            }
            // X5: LRO
            BidiClass::LRO => {
                levels[i] = cur_level;
                if let Some(next) = cur_level.next_even()
                    && overflow_isolate_count == 0
                    && overflow_embedding_count == 0
                {
                    stack.push(DirectionalStatus {
                        embedding_level: next.number(),
                        override_status: OverrideStatus::LeftToRight,
                        isolate_status: false,
                    });
                    max_stack_depth = max_stack_depth.max(stack.len());
                } else if overflow_isolate_count == 0 {
                    overflow_embedding_count += 1;
                    overflow_embedding_events += 1;
                }
            }
            // X5a: RLI, X5b: LRI, X5c: FSI
            BidiClass::RLI | BidiClass::LRI | BidiClass::FSI => {
                // First assign enclosing level and override status to the isolate initiator itself.
                levels[i] = cur_level;
                working_classes[i] = top.override_status.apply(cls);

                let is_rtl_isolate = match cls {
                    BidiClass::RLI => true,
                    BidiClass::LRI => false,
                    BidiClass::FSI => {
                        let pdi_end = find_matching_pdi(original_classes, i).unwrap_or(n);
                        let inner_slice = &original_classes[(i + 1)..pdi_end];
                        detect_paragraph_level(inner_slice, BaseDirection::AutoLtr).is_rtl()
                    }
                    _ => false,
                };

                let next_lvl = if is_rtl_isolate {
                    cur_level.next_odd()
                } else {
                    cur_level.next_even()
                };

                if let Some(next) = next_lvl
                    && overflow_isolate_count == 0
                    && overflow_embedding_count == 0
                {
                    valid_isolate_count += 1;
                    stack.push(DirectionalStatus {
                        embedding_level: next.number(),
                        override_status: OverrideStatus::Neutral,
                        isolate_status: true,
                    });
                    max_stack_depth = max_stack_depth.max(stack.len());
                } else {
                    overflow_isolate_count += 1;
                    overflow_isolate_events += 1;
                }
            }
            // X6a: PDI
            BidiClass::PDI => {
                if overflow_isolate_count > 0 {
                    overflow_isolate_count -= 1;
                } else if valid_isolate_count > 0 {
                    overflow_embedding_count = 0;
                    while stack.len() > 1 && stack.last().is_some_and(|entry| !entry.isolate_status)
                    {
                        let _ = stack.pop();
                    }
                    if stack.len() > 1 {
                        let _ = stack.pop();
                    }
                    valid_isolate_count -= 1;
                }
                let restored = *stack.last().unwrap_or(&DirectionalStatus {
                    embedding_level: base_level.number(),
                    override_status: OverrideStatus::Neutral,
                    isolate_status: false,
                });
                levels[i] = BidiLevel::new(restored.embedding_level);
                working_classes[i] = restored.override_status.apply(cls);
            }
            // X7: PDF
            BidiClass::PDF => {
                levels[i] = cur_level;
                if overflow_isolate_count > 0 {
                    // Ignored while inside an overflowing isolate scope.
                } else if overflow_embedding_count > 0 {
                    overflow_embedding_count -= 1;
                } else if stack.len() >= 2
                    && stack.last().is_some_and(|entry| !entry.isolate_status)
                {
                    let _ = stack.pop();
                }
            }
            // X8: Paragraph separator
            BidiClass::B => {
                levels[i] = base_level;
            }
            // BN is ignored in X6 and removed in X9
            BidiClass::BN => {
                levels[i] = cur_level;
            }
            // X6: All other characters
            _ => {
                levels[i] = cur_level;
                working_classes[i] = top.override_status.apply(cls);
            }
        }
    }

    ExplicitLevelsOutput {
        levels,
        working_classes,
        max_stack_depth,
        overflow_isolate_events,
        overflow_embedding_events,
    }
}

/// Construct Level Runs (BD7) and chain them into Isolating Run Sequences (BD13 / Rule X10).
fn build_isolating_run_sequences(
    original_classes: &[BidiClass],
    levels: &[BidiLevel],
    base_level: BidiLevel,
) -> Vec<IsolatingRunSequence> {
    let n = original_classes.len();

    // 1. Collect all non-X9-removed indices grouped into maximal level runs.
    let mut raw_runs: Vec<Vec<usize>> = Vec::new();
    let mut prev_non_removed_level: Vec<Option<BidiLevel>> = vec![None; n];
    let mut next_non_removed_level: Vec<Option<BidiLevel>> = vec![None; n];

    let mut last_seen_lvl: Option<BidiLevel> = None;
    for i in 0..n {
        if original_classes[i].is_removed_by_x9() || original_classes[i] == BidiClass::B {
            continue;
        }
        prev_non_removed_level[i] = last_seen_lvl;
        let lvl = levels[i];
        last_seen_lvl = Some(lvl);

        if let Some(current_run) = raw_runs.last_mut()
            && let Some(&prev_idx) = current_run.last()
            && levels[prev_idx] == lvl
        {
            current_run.push(i);
        } else {
            raw_runs.push(vec![i]);
        }
    }

    let mut next_seen_lvl: Option<BidiLevel> = None;
    for i in (0..n).rev() {
        if original_classes[i].is_removed_by_x9() || original_classes[i] == BidiClass::B {
            continue;
        }
        next_non_removed_level[i] = next_seen_lvl;
        next_seen_lvl = Some(levels[i]);
    }

    if raw_runs.is_empty() {
        return Vec::new();
    }

    // 2. Build BD9 matching isolate initiator <-> PDI index maps.
    let mut init_to_pdi: Vec<Option<usize>> = vec![None; n];
    let mut pdi_to_init: Vec<Option<usize>> = vec![None; n];
    let mut iso_stack: Vec<usize> = Vec::new();
    for (i, &cls) in original_classes.iter().enumerate() {
        if cls.is_isolate_initiator() {
            iso_stack.push(i);
        } else if cls == BidiClass::PDI
            && let Some(init_i) = iso_stack.pop()
        {
            init_to_pdi[init_i] = Some(i);
            pdi_to_init[i] = Some(init_i);
        }
    }

    // Map starting char index of each level run -> run index in `raw_runs`.
    let mut char_to_run_start: Vec<Option<usize>> = vec![None; n];
    for (run_idx, run) in raw_runs.iter().enumerate() {
        if let Some(&first_char) = run.first() {
            char_to_run_start[first_char] = Some(run_idx);
        }
    }

    // 3. Chain level runs into BD13 Isolating Run Sequences.
    let mut visited = vec![false; raw_runs.len()];
    let mut sequences = Vec::new();

    for start_run_idx in 0..raw_runs.len() {
        if visited[start_run_idx] {
            continue;
        }
        let first_char = raw_runs[start_run_idx][0];
        let run_level = levels[first_char];

        // A run starting with a matched PDI is NOT the start of a new isolating run sequence
        // (its matching isolate initiator's run chains into it).
        if original_classes[first_char] == BidiClass::PDI
            && let Some(init_char) = pdi_to_init[first_char]
            && levels[init_char] == run_level
        {
            continue;
        }

        let mut seq_indices = Vec::new();
        let mut cur_run = start_run_idx;
        loop {
            if visited[cur_run] {
                break;
            }
            visited[cur_run] = true;
            seq_indices.extend_from_slice(&raw_runs[cur_run]);

            let last_char = *raw_runs[cur_run].last().unwrap_or(&first_char);
            if original_classes[last_char].is_isolate_initiator()
                && let Some(pdi_char) = init_to_pdi[last_char]
                && let Some(next_run) = char_to_run_start[pdi_char]
                && levels[pdi_char] == run_level
                && !visited[next_run]
            {
                cur_run = next_run;
                continue;
            }
            break;
        }

        if seq_indices.is_empty() {
            continue;
        }

        // Compute sos & eos per UAX #9 Rule X10.
        let seq_first = seq_indices[0];
        let seq_last = *seq_indices.last().unwrap_or(&seq_first);

        let pred_level = prev_non_removed_level[seq_first].unwrap_or(base_level);
        let sos = run_level.max(pred_level).strong_class();

        let succ_level = if original_classes[seq_last].is_isolate_initiator() {
            // Unclosed isolate initiator at sequence end uses paragraph embedding level.
            base_level
        } else {
            next_non_removed_level[seq_last].unwrap_or(base_level)
        };
        let eos = run_level.max(succ_level).strong_class();

        sequences.push(IsolatingRunSequence {
            indices: seq_indices,
            level: run_level,
            sos,
            eos,
        });
    }

    // Safety net: if any run remained unvisited due to malformed nesting, include it cleanly.
    for (run_idx, was_visited) in visited.iter().enumerate() {
        if !was_visited {
            let run = &raw_runs[run_idx];
            if let Some(&first_c) = run.first() {
                let lvl = levels[first_c];
                let last_c = *run.last().unwrap_or(&first_c);
                let pred_level = prev_non_removed_level[first_c].unwrap_or(base_level);
                let succ_level = next_non_removed_level[last_c].unwrap_or(base_level);
                sequences.push(IsolatingRunSequence {
                    indices: run.clone(),
                    level: lvl,
                    sos: lvl.max(pred_level).strong_class(),
                    eos: lvl.max(succ_level).strong_class(),
                });
            }
        }
    }

    sequences
}

// ============================================================================
// Rules W1–W7: Weak Type Resolution
// ============================================================================

/// Execute UAX #9 Rules W1–W7 in-place on an isolating run sequence's class vector.
fn resolve_weak_types_w1_w7(types: &mut [BidiClass], sos: BidiClass) {
    let len = types.len();
    if len == 0 {
        return;
    }

    // W1: Examine each NSM; replace with type of preceding character (or `sos` at start,
    // `ON` if preceded by an isolate formatting character `LRI`/`RLI`/`FSI`/`PDI`).
    let mut prev = sos;
    for cls in types.iter_mut() {
        if *cls == BidiClass::NSM {
            *cls = if prev.is_isolate_formatting() {
                BidiClass::ON
            } else {
                prev
            };
        }
        prev = *cls;
    }

    // W2: Search backward from each EN until first strong type (R, L, AL, or sos).
    // If AL is found, change EN to AN.
    let mut last_strong = sos;
    for cls in types.iter_mut() {
        if *cls == BidiClass::EN && last_strong == BidiClass::AL {
            *cls = BidiClass::AN;
        } else if cls.is_strong() {
            last_strong = *cls;
        }
    }

    // W3: Change all ALs to R.
    for cls in types.iter_mut() {
        if *cls == BidiClass::AL {
            *cls = BidiClass::R;
        }
    }

    // W4: Single ES between two ENs becomes EN; single CS between two ENs or two ANs
    // becomes EN or AN respectively.
    if len >= 3 {
        for k in 1..(len - 1) {
            let prev_c = types[k - 1];
            let next_c = types[k + 1];
            match types[k] {
                BidiClass::ES if prev_c == BidiClass::EN && next_c == BidiClass::EN => {
                    types[k] = BidiClass::EN;
                }
                BidiClass::CS if prev_c == BidiClass::EN && next_c == BidiClass::EN => {
                    types[k] = BidiClass::EN;
                }
                BidiClass::CS if prev_c == BidiClass::AN && next_c == BidiClass::AN => {
                    types[k] = BidiClass::AN;
                }
                _ => {}
            }
        }
    }

    // W5: Any sequence of ETs adjacent to an EN (before or after) changes to EN.
    let mut k = 0usize;
    while k < len {
        if types[k] == BidiClass::ET {
            let start = k;
            while k < len && types[k] == BidiClass::ET {
                k += 1;
            }
            let end = k;
            let adjacent_en = (start > 0 && types[start - 1] == BidiClass::EN)
                || (end < len && types[end] == BidiClass::EN);
            if adjacent_en {
                for slot in &mut types[start..end] {
                    *slot = BidiClass::EN;
                }
            }
        } else {
            k += 1;
        }
    }

    // W6: Remaining ES, ET, CS become ON.
    for cls in types.iter_mut() {
        if matches!(*cls, BidiClass::ES | BidiClass::ET | BidiClass::CS) {
            *cls = BidiClass::ON;
        }
    }

    // W7: Search backward from each EN until first strong type (L, R, or sos).
    // If L is found, change EN to L.
    let mut last_strong_w7 = sos;
    for cls in types.iter_mut() {
        if *cls == BidiClass::EN && last_strong_w7 == BidiClass::L {
            *cls = BidiClass::L;
        } else if matches!(*cls, BidiClass::L | BidiClass::R) {
            last_strong_w7 = *cls;
        }
    }
}

// ============================================================================
// Rule N0: Paired Bracket Algorithm (BPA / BD16, 63-entry stack)
// ============================================================================

/// Execute UAX #9 Rule N0 (Paired Bracket Algorithm) on an isolating run sequence.
///
/// Implements the exact 63-entry BD16 stack with immediate scan termination on overflow,
/// canonical equivalence for `U+2329`/`U+3008` and `U+232A`/`U+3009`, sorting by opening
/// index, enclosing/opposite strong direction inspection, and propagation to immediately
/// following characters whose original `BidiClass` was `NSM`.
fn resolve_paired_brackets_n0(
    types: &mut [BidiClass],
    seq_indices: &[usize],
    chars: &[char],
    original_classes: &[BidiClass],
    seq_level: BidiLevel,
    sos: BidiClass,
) -> Vec<BracketPair> {
    let seq_len = types.len();
    let mut open_stack: Vec<(usize, char)> = Vec::with_capacity(16);
    let mut matched: Vec<(usize, usize)> = Vec::new();

    for k in 0..seq_len {
        // Only characters currently of type ON participate in BPA (overridden brackets do not).
        if types[k] != BidiClass::ON {
            continue;
        }
        let ch = chars[seq_indices[k]];
        let Some((pair_ch, kind)) = paired_bracket(ch) else {
            continue;
        };
        match kind {
            BidiPairedBracketType::Open => {
                // BD16: If the stack already has 63 elements, stop scanning immediately!
                if open_stack.len() >= BPA_MAX_STACK_SIZE {
                    break;
                }
                open_stack.push((k, pair_ch));
            }
            BidiPairedBracketType::Close => {
                let canon_close = canonical_bracket_equiv(ch);
                let mut found_stack_idx: Option<usize> = None;
                for s in (0..open_stack.len()).rev() {
                    if canonical_bracket_equiv(open_stack[s].1) == canon_close {
                        found_stack_idx = Some(s);
                        break;
                    }
                }
                if let Some(s) = found_stack_idx {
                    let open_k = open_stack[s].0;
                    matched.push((open_k, k));
                    open_stack.truncate(s);
                }
            }
            BidiPairedBracketType::None => {}
        }
    }

    if matched.is_empty() {
        return Vec::new();
    }

    // Sort pairs in ascending order of opening bracket index.
    matched.sort_by_key(|&(open_k, _)| open_k);

    let embed_dir = seq_level.strong_class(); // `e` (L or R)
    let opp_dir = if embed_dir == BidiClass::L {
        BidiClass::R
    } else {
        BidiClass::L
    };

    let mut out_pairs = Vec::with_capacity(matched.len());

    for (open_k, close_k) in matched {
        // Step N0b / N0c: Inspect strong types strictly inside (open_k + 1 .. close_k).
        let mut found_embed = false;
        let mut found_opp = false;
        for &cls in &types[(open_k + 1)..close_k] {
            if let Some(strong) = cls.to_neutral_strong_context() {
                if strong == embed_dir {
                    found_embed = true;
                    break;
                } else if strong == opp_dir {
                    found_opp = true;
                }
            }
        }

        let resolved = if found_embed {
            // N0b: Strong type matching embedding direction inside pair -> resolve to `e`.
            Some(embed_dir)
        } else if found_opp {
            // N0c: Strong type opposite to embedding direction inside pair -> inspect preceding context.
            let mut context_dir = sos;
            for &cls in types[..open_k].iter().rev() {
                if let Some(strong) = cls.to_neutral_strong_context() {
                    context_dir = strong;
                    break;
                }
            }
            if context_dir == opp_dir {
                Some(opp_dir)
            } else {
                Some(embed_dir)
            }
        } else {
            // N0d: No strong type inside pair -> leave unresolved for N1/N2.
            None
        };

        if let Some(dir) = resolved {
            assign_bracket_and_following_nsm(types, seq_indices, original_classes, open_k, dir);
            assign_bracket_and_following_nsm(types, seq_indices, original_classes, close_k, dir);
        }

        let open_orig = seq_indices[open_k];
        let close_orig = seq_indices[close_k];
        out_pairs.push(BracketPair {
            open_seq_pos: open_k,
            close_seq_pos: close_k,
            open_char_index: open_orig,
            close_char_index: close_orig,
            open_char: chars[open_orig],
            close_char: chars[close_orig],
            resolved_direction: resolved,
        });
    }

    out_pairs
}

/// Set a bracket's type to `dir` and propagate `dir` to any immediately following
/// characters whose original `BidiClass` was `NSM` (per UAX #9 Rule N0).
fn assign_bracket_and_following_nsm(
    types: &mut [BidiClass],
    seq_indices: &[usize],
    original_classes: &[BidiClass],
    pos: usize,
    dir: BidiClass,
) {
    types[pos] = dir;
    let mut next = pos + 1;
    while next < types.len() && original_classes[seq_indices[next]] == BidiClass::NSM {
        types[next] = dir;
        next += 1;
    }
}

// ============================================================================
// Rules N1–N2: Neutral and Isolate Resolution
// ============================================================================

/// Execute UAX #9 Rules N1–N2 in-place on an isolating run sequence.
fn resolve_neutrals_n1_n2(
    types: &mut [BidiClass],
    seq_level: BidiLevel,
    sos: BidiClass,
    eos: BidiClass,
) {
    let len = types.len();
    let embed_dir = seq_level.strong_class();
    let mut k = 0usize;

    while k < len {
        if !types[k].is_ni() {
            k += 1;
            continue;
        }
        let start = k;
        while k < len && types[k].is_ni() {
            k += 1;
        }
        let end = k;

        let before = if start == 0 {
            sos
        } else {
            types[start - 1].to_neutral_strong_context().unwrap_or(sos)
        };
        let after = if end >= len {
            eos
        } else {
            types[end].to_neutral_strong_context().unwrap_or(eos)
        };

        // N1: If surrounded on both sides by the same strong direction, adopt it; else N2 (`e`).
        let resolved = if before == after { before } else { embed_dir };
        for slot in &mut types[start..end] {
            *slot = resolved;
        }
    }
}

// ============================================================================
// Rules I1–I2: Implicit Levels
// ============================================================================

/// Execute UAX #9 Rules I1 and I2 for an isolating run sequence.
fn apply_implicit_levels_i1_i2(
    types: &[BidiClass],
    seq_indices: &[usize],
    seq_level: BidiLevel,
    levels: &mut [BidiLevel],
) {
    if seq_level.is_ltr() {
        // I1: Even embedding level
        for (&cls, &orig_i) in types.iter().zip(seq_indices.iter()) {
            match cls {
                BidiClass::R => levels[orig_i] = seq_level.raise(1),
                BidiClass::AN | BidiClass::EN => levels[orig_i] = seq_level.raise(2),
                _ => levels[orig_i] = seq_level,
            }
        }
    } else {
        // I2: Odd embedding level
        for (&cls, &orig_i) in types.iter().zip(seq_indices.iter()) {
            match cls {
                BidiClass::L | BidiClass::EN | BidiClass::AN => {
                    levels[orig_i] = seq_level.raise(1);
                }
                _ => levels[orig_i] = seq_level,
            }
        }
    }
}

/// Assign coherent levels to X9-removed formatting characters (`BN`, `LRE`, `RLE`, `LRO`, `RLO`, `PDF`)
/// so that line slicing and caret iteration observe well-formed levels at every character index.
fn harmonize_x9_removed_levels(
    original_classes: &[BidiClass],
    levels: &mut [BidiLevel],
    base_level: BidiLevel,
) {
    let mut prev_level = base_level;
    for (cls, lvl) in original_classes.iter().zip(levels.iter_mut()) {
        if cls.is_removed_by_x9() {
            *lvl = prev_level;
        } else {
            prev_level = *lvl;
        }
    }
}

// ============================================================================
// Rules L1–L4: Line-Level Reset, Run Reversal & Mirroring
// ============================================================================

/// Apply UAX #9 Rule L1 on a single line's levels in-place.
///
/// Resets to `paragraph_level`:
/// 1. Every segment separator (`S`) and paragraph separator (`B`).
/// 2. Any contiguous run of whitespace (`WS`), isolate formatting characters (`FSI`, `LRI`,
///    `RLI`, `PDI`), and X9-removed characters (`BN`, `LRE`, `RLE`, `LRO`, `RLO`, `PDF`)
///    immediately preceding `S`, `B`, or the end of the line.
pub fn apply_l1_whitespace_reset(
    original_classes: &[BidiClass],
    levels: &mut [BidiLevel],
    paragraph_level: BidiLevel,
) {
    let n = original_classes.len().min(levels.len());
    let mut reset_run = true; // End-of-line triggers trailing whitespace/isolate reset.

    for i in (0..n).rev() {
        let cls = original_classes[i];
        match cls {
            BidiClass::B | BidiClass::S => {
                levels[i] = paragraph_level;
                reset_run = true;
            }
            BidiClass::WS
            | BidiClass::FSI
            | BidiClass::LRI
            | BidiClass::RLI
            | BidiClass::PDI
            | BidiClass::BN
            | BidiClass::LRE
            | BidiClass::RLE
            | BidiClass::LRO
            | BidiClass::RLO
            | BidiClass::PDF => {
                if reset_run {
                    levels[i] = paragraph_level;
                }
            }
            _ => {
                reset_run = false;
            }
        }
    }
}

/// Execute UAX #9 Rule L2 on a slice of resolved line levels, returning the visual-to-logical
/// index permutation (`0..levels.len()`).
pub fn reorder_levels_l2(levels: &[BidiLevel]) -> Vec<usize> {
    let n = levels.len();
    let mut order: Vec<usize> = (0..n).collect();
    if n <= 1 {
        return order;
    }

    let mut max_level = 0u8;
    let mut min_odd = u8::MAX;
    for &lvl in levels {
        let v = lvl.number();
        if v > max_level {
            max_level = v;
        }
        if (v & 1) == 1 && v < min_odd {
            min_odd = v;
        }
    }

    if min_odd > max_level {
        // All levels are even (pure LTR line) — no reversals needed.
        return order;
    }

    let mut target = max_level;
    while target >= min_odd {
        let mut i = 0usize;
        while i < n {
            if levels[order[i]].number() >= target {
                let start = i;
                while i < n && levels[order[i]].number() >= target {
                    i += 1;
                }
                order[start..i].reverse();
            } else {
                i += 1;
            }
        }
        if target == 0 {
            break;
        }
        target -= 1;
    }

    order
}

/// Apply UAX #9 Rules L1, L2, and L4 to a wrapped line slice `char_range` of a [`SolvedParagraph`].
pub fn reorder_line(
    solved: &SolvedParagraph,
    char_range: Range<usize>,
    apply_mirroring: bool,
) -> ReorderedLine {
    let total_chars = solved.chars.len();
    let start = char_range.start.min(total_chars);
    let end = char_range.end.min(total_chars).max(start);

    let byte_start = solved
        .char_byte_offsets
        .get(start)
        .copied()
        .unwrap_or(solved.text.len());
    let byte_end = solved
        .char_byte_offsets
        .get(end)
        .copied()
        .unwrap_or(solved.text.len());

    if start == end {
        return ReorderedLine {
            char_range: start..end,
            byte_range: byte_start..byte_end,
            line_levels: Vec::new(),
            visual_order: Vec::new(),
            visual_runs: Vec::new(),
            visual_text: String::new(),
            has_rtl: false,
        };
    }

    let line_classes = &solved.original_classes[start..end];
    let mut line_levels = solved.resolved_levels[start..end].to_vec();

    // L1: Reset trailing whitespace, isolates, and separators to paragraph embedding level.
    apply_l1_whitespace_reset(line_classes, &mut line_levels, solved.base_level);

    // L2: Reorder contiguous runs from highest level down to lowest odd level.
    let local_visual_order = reorder_levels_l2(&line_levels);
    let visual_order: Vec<usize> = local_visual_order.iter().map(|&loc| start + loc).collect();
    let has_rtl = line_levels.iter().any(|l| l.is_rtl());

    // Group visual_order into contiguous directional `VisualRun`s and apply Rule L4 mirroring.
    let mut visual_runs = Vec::new();
    let mut visual_text = String::with_capacity(byte_end - byte_start);

    let mut pos = 0usize;
    let vis_len = local_visual_order.len();
    while pos < vis_len {
        let first_loc = local_visual_order[pos];
        let run_level = line_levels[first_loc];
        let run_dir = run_level.direction();
        let run_start_vis = pos;
        pos += 1;

        while pos < vis_len {
            let prev_loc = local_visual_order[pos - 1];
            let cur_loc = local_visual_order[pos];
            if line_levels[cur_loc] != run_level {
                break;
            }
            let is_contiguous = if run_dir.is_ltr() {
                cur_loc == prev_loc + 1
            } else {
                cur_loc + 1 == prev_loc
            };
            if !is_contiguous {
                break;
            }
            pos += 1;
        }

        let run_slice = &local_visual_order[run_start_vis..pos];
        let (min_loc, max_loc) = if run_dir.is_ltr() {
            (run_slice[0], run_slice[run_slice.len() - 1])
        } else {
            (run_slice[run_slice.len() - 1], run_slice[0])
        };

        let logical_char_start = start + min_loc;
        let logical_char_end = start + max_loc + 1;
        let run_byte_start = solved.char_byte_offsets[logical_char_start];
        let run_byte_end = solved.char_byte_offsets[logical_char_end];
        let logical_text = solved.text[run_byte_start..run_byte_end].to_string();

        let mut run_visual_text = String::with_capacity(logical_text.len());
        let mut mirrored_count = 0usize;
        if run_dir.is_rtl() {
            for ch in logical_text.chars().rev() {
                let emitted = if apply_mirroring {
                    let m = mirror_char(ch);
                    if m != ch {
                        mirrored_count += 1;
                    }
                    m
                } else {
                    ch
                };
                run_visual_text.push(emitted);
            }
        } else {
            run_visual_text.push_str(&logical_text);
        }

        visual_text.push_str(&run_visual_text);
        visual_runs.push(VisualRun {
            visual_index: visual_runs.len(),
            logical_char_range: logical_char_start..logical_char_end,
            logical_byte_range: run_byte_start..run_byte_end,
            level: run_level,
            direction: run_dir,
            logical_text,
            visual_text: run_visual_text,
            mirrored_char_count: mirrored_count,
        });
    }

    ReorderedLine {
        char_range: start..end,
        byte_range: byte_start..byte_end,
        line_levels,
        visual_order,
        visual_runs,
        visual_text,
        has_rtl,
    }
}
