//! Logical ↔ Visual Caret Placement, Split Selection Rectangles, Visual Arrow Navigation,
//! and Mouse X-Coordinate Hit-Testing for Mixed LTR/RTL Text Lines.
//!
//! Designed for interactive rich-text editors handling mixed Korean (Hangul), CJK, Latin,
//! Arabic, and Hebrew lines:
//! - **Dual-Caret (Strong/Weak) Boundary Geometry**: Distinguishes `Trailing` vs `Leading`
//!   [`CaretAffinity`] at LTR↔RTL directional boundaries and reports both primary (strong)
//!   and secondary (weak) X coordinates for split-flag caret rendering.
//! - **Split / Disjoint Visual Selection Rectangles**: Maps any logical UTF-8 byte range
//!   `start..end` into sorted visual rectangles, merging contiguous visual segments while
//!   preserving distinct disjoint islands across directional transitions.
//! - **Monotonic Visual Arrow Navigation**: Left/Right/Home/End/Word movement across
//!   visual boundary stops (`0..=N`) steps strictly monotonically across RTL islands
//!   without boundary traps or skipped glyphs.
//! - **Exact UTF-8 Byte Hit-Testing**: Resolves arbitrary mouse X coordinates back to
//!   exact UTF-8 byte offsets with proper RTL half-glyph semantics (left half of an RTL
//!   glyph maps to its logical end byte; right half maps to its logical start byte).

use super::uba_solver::ReorderedLine;
use super::{BidiLevel, Direction};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Caret association when a logical byte offset sits on a directional run boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaretAffinity {
    /// Caret attaches to the **preceding** logical character (its trailing visual edge).
    Trailing,
    /// Caret attaches to the **following** logical character (its leading visual edge).
    #[default]
    Leading,
}

impl CaretAffinity {
    /// Return the opposite affinity.
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Trailing => Self::Leading,
            Self::Leading => Self::Trailing,
        }
    }
}

/// Which horizontal edge a hit-test coordinate was clamped to when outside line bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LineClampSide {
    LeftEdge,
    RightEdge,
}

/// Logical caret position expressed as a UTF-8 byte offset plus directional [`CaretAffinity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct LogicalCaret {
    /// UTF-8 byte offset within the parent paragraph string.
    pub byte_offset: usize,
    /// Affinity resolving ambiguity when `byte_offset` falls on an LTR↔RTL run boundary.
    pub affinity: CaretAffinity,
}

impl LogicalCaret {
    #[inline]
    pub const fn new(byte_offset: usize, affinity: CaretAffinity) -> Self {
        Self {
            byte_offset,
            affinity,
        }
    }

    #[inline]
    pub const fn leading(byte_offset: usize) -> Self {
        Self {
            byte_offset,
            affinity: CaretAffinity::Leading,
        }
    }

    #[inline]
    pub const fn trailing(byte_offset: usize) -> Self {
        Self {
            byte_offset,
            affinity: CaretAffinity::Trailing,
        }
    }
}

/// Positioned glyph/character cluster on a visual line (ordered left-to-right).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualClusterBox {
    /// Paragraph-relative logical character index.
    pub logical_char_index: usize,
    /// Paragraph-relative UTF-8 byte range `start..end`.
    pub logical_byte_range: Range<usize>,
    /// Zero-based visual index on this line (`0` = leftmost).
    pub visual_index: usize,
    /// Visual run index in `ReorderedLine::visual_runs`.
    pub visual_run_index: usize,
    /// Left visual X coordinate in pixels.
    pub x: f64,
    /// Horizontal advance width in pixels.
    pub width: f64,
    /// Resolved UAX #9 embedding level of this cluster.
    pub level: BidiLevel,
    /// Horizontal direction (`Ltr` or `Rtl`).
    pub direction: Direction,
    /// Display glyph character (post-L4 mirroring).
    pub glyph_char: char,
    /// Whether the underlying character is whitespace.
    pub is_whitespace: bool,
}

impl VisualClusterBox {
    /// Right visual X coordinate (`x + width`).
    #[inline]
    pub fn right_x(&self) -> f64 {
        self.x + self.width
    }

    /// Visual X coordinate of this cluster's **logical start** (leading edge):
    /// `x` for LTR, `x + width` for RTL.
    #[inline]
    pub fn leading_edge_x(&self) -> f64 {
        if self.direction.is_ltr() {
            self.x
        } else {
            self.x + self.width
        }
    }

    /// Visual X coordinate of this cluster's **logical end** (trailing edge):
    /// `x + width` for LTR, `x` for RTL.
    #[inline]
    pub fn trailing_edge_x(&self) -> f64 {
        if self.direction.is_ltr() {
            self.x + self.width
        } else {
            self.x
        }
    }

    /// Caret corresponding to the **visual left** edge of this cluster.
    #[inline]
    pub fn left_edge_caret(&self) -> LogicalCaret {
        if self.direction.is_ltr() {
            LogicalCaret::leading(self.logical_byte_range.start)
        } else {
            LogicalCaret::trailing(self.logical_byte_range.end)
        }
    }

    /// Caret corresponding to the **visual right** edge of this cluster.
    #[inline]
    pub fn right_edge_caret(&self) -> LogicalCaret {
        if self.direction.is_ltr() {
            LogicalCaret::trailing(self.logical_byte_range.end)
        } else {
            LogicalCaret::leading(self.logical_byte_range.start)
        }
    }
}

/// Strong/weak dual-caret visual placement computed for a [`LogicalCaret`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DualCaretPlacement {
    pub logical_byte_offset: usize,
    pub affinity: CaretAffinity,
    /// X coordinate of the primary (strong) caret corresponding to `affinity`.
    pub primary_x: f64,
    /// Optional X coordinate of the secondary (weak) caret when sitting on an LTR↔RTL boundary.
    pub secondary_x: Option<f64>,
    /// Direction of the run owning the primary caret.
    pub primary_direction: Direction,
    /// Direction of the opposite run when a secondary caret exists.
    pub secondary_direction: Option<Direction>,
    /// Resolved level of the primary caret's run.
    pub primary_level: BidiLevel,
    /// Resolved level of the secondary caret's run, if present.
    pub secondary_level: Option<BidiLevel>,
    /// `true` when `secondary_x.is_some()` (the logical offset splits across two visual positions).
    pub is_directional_boundary: bool,
    /// Top Y coordinate of the line in pixels.
    pub line_top_y: f64,
    /// Height of the caret bar in pixels.
    pub caret_height: f64,
}

/// A single visual selection rectangle covering a contiguous visual segment of a logical selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualSelectionRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub visual_run_index: usize,
    pub logical_byte_range: Range<usize>,
    pub direction: Direction,
    pub level: BidiLevel,
}

impl VisualSelectionRect {
    /// Right visual X coordinate (`x + width`).
    #[inline]
    pub fn right_x(&self) -> f64 {
        self.x + self.width
    }
}

/// Output of horizontal mouse coordinate hit-testing on a bidirectional line.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HitTestResult {
    /// Exact UTF-8 byte offset within the paragraph text.
    pub byte_offset: usize,
    /// Logical character index corresponding to `byte_offset`.
    pub char_index: usize,
    /// Directional affinity at `byte_offset`.
    pub affinity: CaretAffinity,
    /// Snapped visual caret X coordinate in pixels.
    pub caret_x: f64,
    /// Direction of the run that was hit.
    pub run_direction: Direction,
    /// Resolved level of the run that was hit.
    pub level: BidiLevel,
    /// `true` if the queried X fell inside `[line_left_x, line_right_x]`.
    pub is_inside_line: bool,
    /// Clamping side when `is_inside_line == false`.
    pub clamped_side: Option<LineClampSide>,
}

impl HitTestResult {
    /// Convert this hit-test result directly into a [`LogicalCaret`].
    #[inline]
    pub const fn to_caret(self) -> LogicalCaret {
        LogicalCaret {
            byte_offset: self.byte_offset,
            affinity: self.affinity,
        }
    }
}

/// A single visual caret stop at a glyph boundary (`0..=N`), used for monotonic arrow stepping.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VisualBoundaryStop {
    /// Visual X coordinate of this boundary stop.
    pub x: f64,
    /// Caret attached to the cluster immediately to the visual left (if any).
    pub left_caret: Option<LogicalCaret>,
    /// Caret attached to the cluster immediately to the visual right (if any).
    pub right_caret: Option<LogicalCaret>,
    /// Canonical logical byte offset chosen when landing on this visual stop.
    pub logical_byte_offset: usize,
    /// Canonical embedding level at this stop.
    pub level: BidiLevel,
}

impl VisualBoundaryStop {
    /// Canonical [`LogicalCaret`] representing this visual boundary stop.
    pub fn canonical_caret(&self) -> LogicalCaret {
        if let Some(lc) = self.left_caret {
            lc
        } else if let Some(rc) = self.right_caret {
            rc
        } else {
            LogicalCaret::leading(self.logical_byte_offset)
        }
    }
}

// ============================================================================
// BidiLineMapper: Full Logical ↔ Visual Caret, Selection & Hit-Test Engine
// ============================================================================

/// Interactive bidirectional line geometry & caret/selection/hit-test mapper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BidiLineMapper {
    /// Clusters in visual left-to-right order.
    clusters: Vec<VisualClusterBox>,
    /// Map from `local_logical_char_idx` (`0..char_count`) -> `visual_index`.
    logical_to_visual: Vec<usize>,
    /// Paragraph-relative logical character range of this line.
    line_char_range: Range<usize>,
    /// Paragraph-relative UTF-8 byte range of this line.
    line_byte_range: Range<usize>,
    /// Ordered visual boundary stops (`clusters.len() + 1` entries for non-empty lines).
    boundary_stops: Vec<VisualBoundaryStop>,
    /// Base horizontal direction of the enclosing paragraph.
    base_direction: Direction,
    /// Leftmost X coordinate of the line.
    line_origin_x: f64,
    /// Top Y coordinate of the line.
    line_top_y: f64,
    /// Line height in pixels.
    line_height: f64,
    /// Total visual advance width of the line.
    line_width: f64,
}

impl BidiLineMapper {
    /// Construct a [`BidiLineMapper`] from a [`ReorderedLine`] and per-character advance widths.
    ///
    /// `char_widths` may either be indexed over the full paragraph (`char_widths.len() >= line.char_range.end`)
    /// or over just this line (`char_widths.len() == line.char_range.len()`). Missing entries
    /// safely fall back to `8.0` px.
    pub fn from_reordered_line(
        paragraph_text: &str,
        line: &ReorderedLine,
        char_widths: &[f64],
        line_origin_x: f64,
        line_top_y: f64,
        line_height: f64,
        base_direction: Direction,
    ) -> Self {
        let char_count = line.char_range.end.saturating_sub(line.char_range.start);
        if char_count == 0 || line.visual_order.is_empty() {
            let stop = VisualBoundaryStop {
                x: line_origin_x,
                left_caret: None,
                right_caret: None,
                logical_byte_offset: line.byte_range.start,
                level: base_direction.base_level(),
            };
            return Self {
                clusters: Vec::new(),
                logical_to_visual: Vec::new(),
                line_char_range: line.char_range.clone(),
                line_byte_range: line.byte_range.clone(),
                boundary_stops: vec![stop],
                base_direction,
                line_origin_x,
                line_top_y,
                line_height,
                line_width: 0.0,
            };
        }

        // Build per-char byte ranges & char values for the paragraph slice.
        let mut local_char_bytes: Vec<(Range<usize>, char)> = Vec::with_capacity(char_count);
        let line_slice = &paragraph_text[line.byte_range.clone()];
        for (rel_byte, ch) in line_slice.char_indices() {
            let abs_start = line.byte_range.start + rel_byte;
            let abs_end = abs_start + ch.len_utf8();
            local_char_bytes.push((abs_start..abs_end, ch));
        }

        // Map each visual position to its run index.
        let mut char_to_run_idx = vec![0usize; char_count];
        for run in &line.visual_runs {
            for abs_c in run.logical_char_range.clone() {
                if line.char_range.contains(&abs_c) {
                    char_to_run_idx[abs_c - line.char_range.start] = run.visual_index;
                }
            }
        }

        let widths_are_paragraph_indexed = char_widths.len() >= line.char_range.end
            && (line.char_range.start > 0 || char_widths.len() > char_count);

        let mut clusters = Vec::with_capacity(char_count);
        let mut logical_to_visual = vec![0usize; char_count];
        let mut cur_x = line_origin_x;

        for (vis_idx, &abs_char_idx) in line.visual_order.iter().enumerate() {
            let loc = abs_char_idx.saturating_sub(line.char_range.start);
            if loc >= local_char_bytes.len() {
                continue;
            }
            let (ref byte_range, orig_ch) = local_char_bytes[loc];
            let level = line
                .line_levels
                .get(loc)
                .copied()
                .unwrap_or_else(|| base_direction.base_level());
            let direction = level.direction();
            let width = if widths_are_paragraph_indexed {
                char_widths.get(abs_char_idx).copied().unwrap_or(8.0)
            } else {
                char_widths.get(loc).copied().unwrap_or(8.0)
            }
            .max(0.0);

            let glyph_char = if direction.is_rtl() {
                super::class_tables::mirror_char(orig_ch)
            } else {
                orig_ch
            };

            logical_to_visual[loc] = clusters.len();
            clusters.push(VisualClusterBox {
                logical_char_index: abs_char_idx,
                logical_byte_range: byte_range.clone(),
                visual_index: vis_idx,
                visual_run_index: char_to_run_idx[loc],
                x: cur_x,
                width,
                level,
                direction,
                glyph_char,
                is_whitespace: orig_ch.is_whitespace(),
            });
            cur_x += width;
        }

        let line_width = (cur_x - line_origin_x).max(0.0);
        let boundary_stops = build_boundary_stops(&clusters, line_origin_x, line.byte_range.start);

        Self {
            clusters,
            logical_to_visual,
            line_char_range: line.char_range.clone(),
            line_byte_range: line.byte_range.clone(),
            boundary_stops,
            base_direction,
            line_origin_x,
            line_top_y,
            line_height,
            line_width,
        }
    }

    /// Construct a [`BidiLineMapper`] with uniform advance width per character (ideal for
    /// monospace grids, unit tests, and deterministic geometry verification).
    pub fn from_uniform_width(
        paragraph_text: &str,
        line: &ReorderedLine,
        cell_width: f64,
        line_height: f64,
        base_direction: Direction,
    ) -> Self {
        let n = line.char_range.end.saturating_sub(line.char_range.start);
        let widths = vec![cell_width; n];
        Self::from_reordered_line(
            paragraph_text,
            line,
            &widths,
            0.0,
            0.0,
            line_height,
            base_direction,
        )
    }

    /// Clusters in visual left-to-right order.
    #[inline]
    pub fn clusters(&self) -> &[VisualClusterBox] {
        &self.clusters
    }

    /// Ordered visual boundary stops (`0..=N`).
    #[inline]
    pub fn boundary_stops(&self) -> &[VisualBoundaryStop] {
        &self.boundary_stops
    }

    /// Total horizontal width of the line in pixels.
    #[inline]
    pub const fn line_width(&self) -> f64 {
        self.line_width
    }

    /// Left visual X coordinate of the line.
    #[inline]
    pub const fn line_left_x(&self) -> f64 {
        self.line_origin_x
    }

    /// Right visual X coordinate of the line.
    #[inline]
    pub fn line_right_x(&self) -> f64 {
        self.line_origin_x + self.line_width
    }

    /// Paragraph-relative logical UTF-8 byte range covered by this line.
    #[inline]
    pub fn line_byte_range(&self) -> Range<usize> {
        self.line_byte_range.clone()
    }

    /// Paragraph-relative logical character range covered by this line.
    #[inline]
    pub fn line_char_range(&self) -> Range<usize> {
        self.line_char_range.clone()
    }

    /// Convert a paragraph-relative logical character index to its visual cluster index.
    pub fn logical_to_visual_index(&self, logical_char_idx: usize) -> Option<usize> {
        if logical_char_idx < self.line_char_range.start
            || logical_char_idx >= self.line_char_range.end
        {
            return None;
        }
        let loc = logical_char_idx - self.line_char_range.start;
        self.logical_to_visual.get(loc).copied()
    }

    /// Convert a visual cluster index to its paragraph-relative logical character index.
    pub fn visual_to_logical_index(&self, visual_idx: usize) -> Option<usize> {
        self.clusters.get(visual_idx).map(|c| c.logical_char_index)
    }

    /// Find the visual cluster whose logical byte range starts at `byte_offset`.
    fn cluster_starting_at_byte(&self, byte_offset: usize) -> Option<&VisualClusterBox> {
        self.clusters
            .iter()
            .find(|c| c.logical_byte_range.start == byte_offset)
    }

    /// Find the visual cluster whose logical byte range ends at `byte_offset`.
    fn cluster_ending_at_byte(&self, byte_offset: usize) -> Option<&VisualClusterBox> {
        self.clusters
            .iter()
            .find(|c| c.logical_byte_range.end == byte_offset)
    }

    /// Snap an arbitrary byte offset to a valid UTF-8 character boundary within this line.
    pub fn snap_byte_offset(&self, byte_offset: usize) -> usize {
        if byte_offset <= self.line_byte_range.start {
            return self.line_byte_range.start;
        }
        if byte_offset >= self.line_byte_range.end {
            return self.line_byte_range.end;
        }
        for c in &self.clusters {
            if c.logical_byte_range.start == byte_offset || c.logical_byte_range.end == byte_offset
            {
                return byte_offset;
            }
            if byte_offset > c.logical_byte_range.start && byte_offset < c.logical_byte_range.end {
                return c.logical_byte_range.start;
            }
        }
        self.line_byte_range.end
    }

    // ------------------------------------------------------------------------
    // Strong / Weak Dual-Caret Placement
    // ------------------------------------------------------------------------

    /// Compute the strong (primary) and optional weak (secondary) visual caret coordinates
    /// for a [`LogicalCaret`].
    ///
    /// At an LTR↔RTL directional boundary, the preceding character's trailing edge and the
    /// following character's leading edge occupy two distinct X coordinates. Both are returned
    /// so editors can render standard strong/weak split carets.
    pub fn caret_placement(&self, caret: LogicalCaret) -> DualCaretPlacement {
        let base_lvl = self.base_direction.base_level();
        if self.clusters.is_empty() {
            return DualCaretPlacement {
                logical_byte_offset: self.line_byte_range.start,
                affinity: caret.affinity,
                primary_x: self.line_origin_x,
                secondary_x: None,
                primary_direction: self.base_direction,
                secondary_direction: None,
                primary_level: base_lvl,
                secondary_level: None,
                is_directional_boundary: false,
                line_top_y: self.line_top_y,
                caret_height: self.line_height,
            };
        }

        let offset = self.snap_byte_offset(caret.byte_offset);
        let prev_cluster = self.cluster_ending_at_byte(offset);
        let next_cluster = self.cluster_starting_at_byte(offset);

        // Paragraph-start visual anchor: left edge for LTR base, right edge for RTL base.
        let para_start_x = if self.base_direction.is_ltr() {
            self.line_left_x()
        } else {
            self.line_right_x()
        };
        // Paragraph-end visual anchor: right edge for LTR base, left edge for RTL base.
        let para_end_x = if self.base_direction.is_ltr() {
            self.line_right_x()
        } else {
            self.line_left_x()
        };

        let trailing_anchor = match prev_cluster {
            Some(c) => (c.trailing_edge_x(), c.direction, c.level),
            None => (para_start_x, self.base_direction, base_lvl),
        };
        let leading_anchor = match next_cluster {
            Some(c) => (c.leading_edge_x(), c.direction, c.level),
            None => (para_end_x, self.base_direction, base_lvl),
        };

        let (primary, other) = match caret.affinity {
            CaretAffinity::Trailing => (trailing_anchor, leading_anchor),
            CaretAffinity::Leading => (leading_anchor, trailing_anchor),
        };

        let split = (primary.0 - other.0).abs() > 1e-4;
        DualCaretPlacement {
            logical_byte_offset: offset,
            affinity: caret.affinity,
            primary_x: primary.0,
            secondary_x: split.then_some(other.0),
            primary_direction: primary.1,
            secondary_direction: split.then_some(other.1),
            primary_level: primary.2,
            secondary_level: split.then_some(other.2),
            is_directional_boundary: split,
            line_top_y: self.line_top_y,
            caret_height: self.line_height,
        }
    }

    /// Convenience helper returning the primary visual X coordinate for `(byte_offset, affinity)`.
    #[inline]
    pub fn logical_byte_to_visual_x(&self, byte_offset: usize, affinity: CaretAffinity) -> f64 {
        self.caret_placement(LogicalCaret::new(byte_offset, affinity))
            .primary_x
    }

    // ------------------------------------------------------------------------
    // Split / Disjoint Visual Selection Rectangles
    // ------------------------------------------------------------------------

    /// Compute sorted visual selection rectangles for logical UTF-8 byte range `byte_start..byte_end`.
    ///
    /// - Reversed ranges (`byte_start > byte_end`) are normalized automatically.
    /// - Visually adjacent selected clusters sharing the same visual run & direction are
    ///   merged into a single rectangle.
    /// - When a contiguous logical selection spans mixed LTR/RTL runs (e.g., Korean + Arabic),
    ///   multiple disjoint [`VisualSelectionRect`] islands are returned in visual left-to-right order.
    pub fn visual_selection_rects(
        &self,
        byte_start: usize,
        byte_end: usize,
    ) -> Vec<VisualSelectionRect> {
        let (sel_start, sel_end) = if byte_start <= byte_end {
            (byte_start, byte_end)
        } else {
            (byte_end, byte_start)
        };
        if sel_start >= sel_end || self.clusters.is_empty() {
            return Vec::new();
        }
        let clamped_start = sel_start.max(self.line_byte_range.start);
        let clamped_end = sel_end.min(self.line_byte_range.end);
        if clamped_start >= clamped_end {
            return Vec::new();
        }

        let mut rects: Vec<VisualSelectionRect> = Vec::new();
        for cluster in &self.clusters {
            let overlap_start = cluster.logical_byte_range.start.max(clamped_start);
            let overlap_end = cluster.logical_byte_range.end.min(clamped_end);
            if overlap_start >= overlap_end {
                continue;
            }

            let can_merge = rects.last().is_some_and(|prev| {
                prev.visual_run_index == cluster.visual_run_index
                    && prev.direction == cluster.direction
                    && prev.level == cluster.level
                    && (prev.right_x() - cluster.x).abs() <= 1e-4
            });

            if can_merge && let Some(prev) = rects.last_mut() {
                prev.width = (cluster.right_x() - prev.x).max(0.0);
                prev.logical_byte_range.start = prev
                    .logical_byte_range
                    .start
                    .min(cluster.logical_byte_range.start);
                prev.logical_byte_range.end = prev
                    .logical_byte_range
                    .end
                    .max(cluster.logical_byte_range.end);
            } else {
                rects.push(VisualSelectionRect {
                    x: cluster.x,
                    y: self.line_top_y,
                    width: cluster.width,
                    height: self.line_height,
                    visual_run_index: cluster.visual_run_index,
                    logical_byte_range: cluster.logical_byte_range.clone(),
                    direction: cluster.direction,
                    level: cluster.level,
                });
            }
        }

        rects
    }

    // ------------------------------------------------------------------------
    // Mouse X-Coordinate Hit-Testing
    // ------------------------------------------------------------------------

    /// Map a horizontal pointer X coordinate back to an exact UTF-8 byte offset and affinity.
    ///
    /// Respects RTL half-glyph semantics: hitting the left half of an RTL glyph maps to its
    /// logical end byte (`Trailing`), while hitting the right half maps to its logical start
    /// byte (`Leading`).
    pub fn hit_test_x(&self, x: f64) -> HitTestResult {
        let base_lvl = self.base_direction.base_level();
        if self.clusters.is_empty() {
            return HitTestResult {
                byte_offset: self.line_byte_range.start,
                char_index: self.line_char_range.start,
                affinity: CaretAffinity::Leading,
                caret_x: self.line_origin_x,
                run_direction: self.base_direction,
                level: base_lvl,
                is_inside_line: false,
                clamped_side: Some(if x < self.line_origin_x {
                    LineClampSide::LeftEdge
                } else {
                    LineClampSide::RightEdge
                }),
            };
        }

        let left_x = self.line_left_x();
        let right_x = self.line_right_x();

        if x < left_x {
            let first = &self.clusters[0];
            let caret = first.left_edge_caret();
            let char_idx = if first.direction.is_ltr() {
                first.logical_char_index
            } else {
                first.logical_char_index + 1
            };
            return HitTestResult {
                byte_offset: caret.byte_offset,
                char_index: char_idx,
                affinity: caret.affinity,
                caret_x: left_x,
                run_direction: first.direction,
                level: first.level,
                is_inside_line: false,
                clamped_side: Some(LineClampSide::LeftEdge),
            };
        }

        if x >= right_x {
            let last = &self.clusters[self.clusters.len() - 1];
            let caret = last.right_edge_caret();
            let char_idx = if last.direction.is_ltr() {
                last.logical_char_index + 1
            } else {
                last.logical_char_index
            };
            return HitTestResult {
                byte_offset: caret.byte_offset,
                char_index: char_idx,
                affinity: caret.affinity,
                caret_x: right_x,
                run_direction: last.direction,
                level: last.level,
                is_inside_line: false,
                clamped_side: Some(LineClampSide::RightEdge),
            };
        }

        // Binary search visual clusters sorted by `x` ascending.
        let idx = self
            .clusters
            .partition_point(|c| c.right_x() <= x)
            .min(self.clusters.len() - 1);
        let cluster = &self.clusters[idx];
        let mid = cluster.x + cluster.width * 0.5;
        let hit_left_half = x < mid;

        let (caret, caret_x, char_idx) = if hit_left_half {
            let c_idx = if cluster.direction.is_ltr() {
                cluster.logical_char_index
            } else {
                cluster.logical_char_index + 1
            };
            (cluster.left_edge_caret(), cluster.x, c_idx)
        } else {
            let c_idx = if cluster.direction.is_ltr() {
                cluster.logical_char_index + 1
            } else {
                cluster.logical_char_index
            };
            (cluster.right_edge_caret(), cluster.right_x(), c_idx)
        };

        HitTestResult {
            byte_offset: caret.byte_offset,
            char_index: char_idx,
            affinity: caret.affinity,
            caret_x,
            run_direction: cluster.direction,
            level: cluster.level,
            is_inside_line: true,
            clamped_side: None,
        }
    }

    // ------------------------------------------------------------------------
    // Visual Left / Right / Home / End / Word Arrow Navigation
    // ------------------------------------------------------------------------

    /// Locate the visual boundary stop index matching `caret`'s primary visual X.
    fn current_stop_index(&self, caret: LogicalCaret) -> usize {
        if self.boundary_stops.len() <= 1 {
            return 0;
        }
        let target_x = self.caret_placement(caret).primary_x;
        let mut best_idx = 0usize;
        let mut best_dist = f64::INFINITY;
        for (idx, stop) in self.boundary_stops.iter().enumerate() {
            let d = (stop.x - target_x).abs();
            if d < best_dist {
                best_dist = d;
                best_idx = idx;
            }
        }
        best_idx
    }

    /// Move the caret one visual glyph step to the **left** (decreasing visual X), stepping
    /// cleanly across LTR↔RTL island boundaries without trapping.
    pub fn move_caret_visual_left(&self, caret: LogicalCaret) -> LogicalCaret {
        if self.boundary_stops.len() <= 1 {
            return caret;
        }
        let cur = self.current_stop_index(caret);
        if cur == 0 {
            return self.boundary_stops[0].canonical_caret();
        }
        self.boundary_stops[cur - 1].canonical_caret()
    }

    /// Move the caret one visual glyph step to the **right** (increasing visual X), stepping
    /// cleanly across LTR↔RTL island boundaries without trapping.
    pub fn move_caret_visual_right(&self, caret: LogicalCaret) -> LogicalCaret {
        if self.boundary_stops.len() <= 1 {
            return caret;
        }
        let cur = self.current_stop_index(caret);
        let last = self.boundary_stops.len() - 1;
        if cur >= last {
            return self.boundary_stops[last].canonical_caret();
        }
        self.boundary_stops[cur + 1].canonical_caret()
    }

    /// Move the caret to the visual leftmost edge of the line (`Home` in LTR / visual start).
    pub fn move_caret_visual_home(&self) -> LogicalCaret {
        self.boundary_stops
            .first()
            .map(VisualBoundaryStop::canonical_caret)
            .unwrap_or_else(|| LogicalCaret::leading(self.line_byte_range.start))
    }

    /// Move the caret to the visual rightmost edge of the line (`End` in LTR / visual end).
    pub fn move_caret_visual_end(&self) -> LogicalCaret {
        self.boundary_stops
            .last()
            .map(VisualBoundaryStop::canonical_caret)
            .unwrap_or_else(|| LogicalCaret::trailing(self.line_byte_range.end))
    }

    /// Move the caret one visual word boundary to the left (`Ctrl+Left` / `Option+Left`).
    pub fn move_caret_word_visual_left(&self, caret: LogicalCaret) -> LogicalCaret {
        if self.clusters.is_empty() {
            return caret;
        }
        let mut stop = self.current_stop_index(caret);
        if stop == 0 {
            return self.boundary_stops[0].canonical_caret();
        }
        // Skip whitespace clusters immediately to the left.
        while stop > 0 && self.clusters[stop - 1].is_whitespace {
            stop -= 1;
        }
        // Advance across the non-whitespace word to its left edge.
        while stop > 0 && !self.clusters[stop - 1].is_whitespace {
            stop -= 1;
        }
        self.boundary_stops[stop].canonical_caret()
    }

    /// Move the caret one visual word boundary to the right (`Ctrl+Right` / `Option+Right`).
    pub fn move_caret_word_visual_right(&self, caret: LogicalCaret) -> LogicalCaret {
        if self.clusters.is_empty() {
            return caret;
        }
        let last = self.clusters.len();
        let mut stop = self.current_stop_index(caret);
        if stop >= last {
            return self.boundary_stops[last].canonical_caret();
        }
        // Skip whitespace clusters immediately to the right.
        while stop < last && self.clusters[stop].is_whitespace {
            stop += 1;
        }
        // Advance across the non-whitespace word to its right edge.
        while stop < last && !self.clusters[stop].is_whitespace {
            stop += 1;
        }
        self.boundary_stops[stop].canonical_caret()
    }
}

/// Build the `N + 1` visual boundary stops (`x_0 ..= x_N`) from left-to-right visual clusters.
fn build_boundary_stops(
    clusters: &[VisualClusterBox],
    line_origin_x: f64,
    line_byte_start: usize,
) -> Vec<VisualBoundaryStop> {
    let n = clusters.len();
    if n == 0 {
        return vec![VisualBoundaryStop {
            x: line_origin_x,
            left_caret: None,
            right_caret: None,
            logical_byte_offset: line_byte_start,
            level: BidiLevel::LTR,
        }];
    }

    let mut stops = Vec::with_capacity(n + 1);

    // Stop 0: Leftmost edge of visual cluster 0.
    let c0 = &clusters[0];
    let c0_left = c0.left_edge_caret();
    stops.push(VisualBoundaryStop {
        x: c0.x,
        left_caret: None,
        right_caret: Some(c0_left),
        logical_byte_offset: c0_left.byte_offset,
        level: c0.level,
    });

    // Interior stops 1..n: between cluster[k - 1] and cluster[k].
    for k in 1..n {
        let left_c = &clusters[k - 1];
        let right_c = &clusters[k];
        let left_caret = left_c.right_edge_caret();
        let right_caret = right_c.left_edge_caret();
        // Choose canonical offset from the left cluster (guaranteed primary_x == left_c.right_x()).
        stops.push(VisualBoundaryStop {
            x: left_c.right_x(),
            left_caret: Some(left_caret),
            right_caret: Some(right_caret),
            logical_byte_offset: left_caret.byte_offset,
            level: left_c.level,
        });
    }

    // Stop n: Rightmost edge of last visual cluster.
    let cn = &clusters[n - 1];
    let cn_right = cn.right_edge_caret();
    stops.push(VisualBoundaryStop {
        x: cn.right_x(),
        left_caret: Some(cn_right),
        right_caret: None,
        logical_byte_offset: cn_right.byte_offset,
        level: cn.level,
    });

    stops
}

// ============================================================================
// MultiLineCaretNavigator: Multi-Line Selections & Up/Down Preferred-X Navigation
// ============================================================================

/// Multi-line bidirectional caret & selection navigator managing wrapped lines within a paragraph.
#[derive(Debug, Clone, Default)]
pub struct MultiLineCaretNavigator {
    lines: Vec<BidiLineMapper>,
}

impl MultiLineCaretNavigator {
    /// Construct a navigator from pre-built per-line [`BidiLineMapper`]s (ordered top-to-bottom).
    pub fn new(lines: Vec<BidiLineMapper>) -> Self {
        Self { lines }
    }

    /// Number of visual lines.
    #[inline]
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Borrow all per-line mappers.
    #[inline]
    pub fn lines(&self) -> &[BidiLineMapper] {
        &self.lines
    }

    /// Locate the visual line index owning `byte_offset`.
    pub fn line_index_for_byte(&self, byte_offset: usize) -> Option<usize> {
        for (idx, line) in self.lines.iter().enumerate() {
            let r = line.line_byte_range();
            if (r.start..=r.end).contains(&byte_offset) {
                return Some(idx);
            }
        }
        if self.lines.is_empty() {
            None
        } else {
            Some(self.lines.len() - 1)
        }
    }

    /// Collect all visual selection rectangles across every wrapped line intersecting `byte_start..byte_end`.
    pub fn selection_rects(&self, byte_start: usize, byte_end: usize) -> Vec<VisualSelectionRect> {
        let mut all = Vec::new();
        for line in &self.lines {
            all.extend(line.visual_selection_rects(byte_start, byte_end));
        }
        all
    }

    /// Hit-test a 2D point `(x, y)` against the stacked lines.
    pub fn hit_test_point(&self, x: f64, y: f64) -> Option<(usize, HitTestResult)> {
        if self.lines.is_empty() {
            return None;
        }
        let mut chosen = 0usize;
        for (idx, line) in self.lines.iter().enumerate() {
            let bottom = line.line_top_y + line.line_height;
            if (line.line_top_y..bottom).contains(&y) {
                chosen = idx;
                break;
            }
            if y >= bottom {
                chosen = idx;
            }
        }
        Some((chosen, self.lines[chosen].hit_test_x(x)))
    }

    /// Move caret vertically up one visual line while preserving the user's `preferred_x`.
    pub fn move_caret_up(
        &self,
        current_line: usize,
        preferred_x: f64,
    ) -> Option<(usize, LogicalCaret)> {
        if current_line == 0 || current_line >= self.lines.len() {
            return None;
        }
        let target_line = current_line - 1;
        let hit = self.lines[target_line].hit_test_x(preferred_x);
        Some((target_line, hit.to_caret()))
    }

    /// Move caret vertically down one visual line while preserving the user's `preferred_x`.
    pub fn move_caret_down(
        &self,
        current_line: usize,
        preferred_x: f64,
    ) -> Option<(usize, LogicalCaret)> {
        if current_line + 1 >= self.lines.len() {
            return None;
        }
        let target_line = current_line + 1;
        let hit = self.lines[target_line].hit_test_x(preferred_x);
        Some((target_line, hit.to_caret()))
    }
}
