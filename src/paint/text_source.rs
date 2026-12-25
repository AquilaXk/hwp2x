//! Bidirectional [`TextSourceTable`] mapping logical document coordinates
//! `(section_idx, para_idx, char_offset)` to rendered visual glyph/run boxes
//! `(page_idx, x, y, width, height, baseline_y, text)` with fast spatial hit-testing
//! and multi-line/multi-page selection-rectangle queries.

use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stable identifier referencing an entry in [`TextSourceTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TextSourceId(pub u32);

/// Logical character coordinate in the source document tree.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub struct LogicalPos {
    pub section_idx: usize,
    pub para_idx: usize,
    pub char_offset: usize,
}

impl LogicalPos {
    pub const fn new(section_idx: usize, para_idx: usize, char_offset: usize) -> Self {
        Self {
            section_idx,
            para_idx,
            char_offset,
        }
    }
}

/// Visual geometry and logical source mapping for a rendered text run or glyph box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualGlyphBox {
    pub id: TextSourceId,
    pub page_idx: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub baseline_y: f64,
    pub text: String,
    pub logical_start: LogicalPos,
    /// Number of Unicode scalar values (`char`s) covered by this box.
    pub char_len: usize,
    /// Optional per-character cumulative X advances (length `char_len + 1`, starting at `0.0`)
    /// relative to `x` for exact sub-run caret placement and selection slicing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_offsets_x: Option<Vec<f64>>,
    #[serde(default)]
    pub is_rtl: bool,
    #[serde(default)]
    pub ends_line: bool,
    #[serde(default)]
    pub ends_paragraph: bool,
}

impl VisualGlyphBox {
    pub fn logical_end(&self) -> LogicalPos {
        LogicalPos::new(
            self.logical_start.section_idx,
            self.logical_start.para_idx,
            self.logical_start.char_offset + self.char_len,
        )
    }

    pub fn rect(&self) -> RectPx {
        crate::paint::rect_px(self.x, self.y, self.width, self.height)
    }

    pub fn is_finite(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.width >= 0.0
            && self.height.is_finite()
            && self.height >= 0.0
            && self.baseline_y.is_finite()
            && self
                .char_offsets_x
                .as_ref()
                .is_none_or(|offs| offs.iter().all(|v| v.is_finite()))
    }

    /// Compute horizontal X coordinate for local character boundary `char_idx` in `0..=char_len`.
    pub fn x_for_char_index(&self, char_idx: usize) -> f64 {
        let clamped = char_idx.min(self.char_len);
        if let Some(offsets) = &self.char_offsets_x
            && offsets.len() == self.char_len + 1
        {
            return if self.is_rtl {
                self.x + self.width - offsets[clamped]
            } else {
                self.x + offsets[clamped]
            };
        }
        if self.char_len == 0 {
            return self.x;
        }
        let frac = clamped as f64 / self.char_len as f64;
        if self.is_rtl {
            self.x + self.width * (1.0 - frac)
        } else {
            self.x + self.width * frac
        }
    }

    /// Map a visual X coordinate onto the nearest local character boundary in `0..=char_len`.
    pub fn char_index_for_x(&self, query_x: f64) -> usize {
        if self.char_len == 0 || self.width <= 1e-9 {
            return 0;
        }
        if let Some(offsets) = &self.char_offsets_x
            && offsets.len() == self.char_len + 1
        {
            let local = if self.is_rtl {
                (self.x + self.width - query_x).clamp(0.0, self.width)
            } else {
                (query_x - self.x).clamp(0.0, self.width)
            };
            let mut best_idx = 0usize;
            let mut best_dist = (local - offsets[0]).abs();
            for (idx, &pos) in offsets.iter().enumerate().skip(1) {
                let d = (local - pos).abs();
                if d < best_dist {
                    best_dist = d;
                    best_idx = idx;
                }
            }
            return best_idx;
        }
        let frac = if self.is_rtl {
            ((self.x + self.width - query_x) / self.width).clamp(0.0, 1.0)
        } else {
            ((query_x - self.x) / self.width).clamp(0.0, 1.0)
        };
        (frac * self.char_len as f64)
            .round()
            .clamp(0.0, self.char_len as f64) as usize
    }

    /// Compute horizontal visual slice `(slice_x, slice_width)` for local range `[lo, hi)`.
    pub fn visual_slice(&self, lo: usize, hi: usize) -> (f64, f64) {
        let a = self.x_for_char_index(lo);
        let b = self.x_for_char_index(hi);
        let left = a.min(b);
        let right = a.max(b);
        (left, (right - left).max(0.0))
    }
}

/// Result of a spatial [`TextSourceTable::hit_test`] query.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HitTestResult {
    pub source_id: TextSourceId,
    pub page_idx: usize,
    pub logical_pos: LogicalPos,
    pub char_index_in_run: usize,
    pub caret_x: f64,
    pub top_y: f64,
    pub height: f64,
    pub distance_px: f64,
    pub exact_hit: bool,
}

/// Highlight rectangle returned by [`TextSourceTable::selection_rects`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionRect {
    pub page_idx: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub baseline_y: f64,
    pub source_id: TextSourceId,
}

/// Bidirectional logical <-> visual text source index supporting spatial hit-testing,
/// caret placement, and multi-line/multi-page selection-rectangle computation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSourceTable {
    entries: Vec<VisualGlyphBox>,
    /// Per-page list of entry indices (rebuilt lazily/eagerly in deterministic `BTreeMap`).
    #[serde(skip)]
    by_page: BTreeMap<usize, Vec<usize>>,
    /// Per `(section_idx, para_idx)` list of entry indices sorted by `logical_start.char_offset`.
    #[serde(skip)]
    by_para: BTreeMap<(usize, usize), Vec<usize>>,
}

impl TextSourceTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[VisualGlyphBox] {
        &self.entries
    }

    pub fn get(&self, id: TextSourceId) -> Option<&VisualGlyphBox> {
        self.entries.get(id.0 as usize)
    }

    /// Rebuild internal spatial and paragraph lookup indices after deserialization.
    pub fn rebuild_indices(&mut self) {
        self.by_page.clear();
        self.by_para.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            self.by_page.entry(entry.page_idx).or_default().push(idx);
            self.by_para
                .entry((
                    entry.logical_start.section_idx,
                    entry.logical_start.para_idx,
                ))
                .or_default()
                .push(idx);
        }
        for indices in self.by_para.values_mut() {
            indices.sort_by_key(|&i| self.entries[i].logical_start.char_offset);
        }
    }

    /// Insert a rendered text run box and return its allocated [`TextSourceId`].
    #[allow(clippy::too_many_arguments)]
    pub fn insert_run(
        &mut self,
        logical_start: LogicalPos,
        page_idx: usize,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        baseline_y: f64,
        text: impl Into<String>,
    ) -> TextSourceId {
        let text = text.into();
        let char_len = text.chars().count();
        let id = TextSourceId(self.entries.len() as u32);
        self.push_box(VisualGlyphBox {
            id,
            page_idx,
            x,
            y,
            width,
            height,
            baseline_y,
            text,
            logical_start,
            char_len,
            char_offsets_x: None,
            is_rtl: false,
            ends_line: false,
            ends_paragraph: false,
        })
    }

    /// Push a fully configured [`VisualGlyphBox`], assigning its sequential [`TextSourceId`].
    pub fn push_box(&mut self, mut entry: VisualGlyphBox) -> TextSourceId {
        let idx = self.entries.len();
        let id = TextSourceId(idx as u32);
        entry.id = id;
        if entry.char_len == 0 && !entry.text.is_empty() {
            entry.char_len = entry.text.chars().count();
        }
        let page_idx = entry.page_idx;
        let para_key = (
            entry.logical_start.section_idx,
            entry.logical_start.para_idx,
        );
        let char_off = entry.logical_start.char_offset;

        self.entries.push(entry);
        self.by_page.entry(page_idx).or_default().push(idx);

        let para_list = self.by_para.entry(para_key).or_default();
        let insert_pos =
            para_list.partition_point(|&i| self.entries[i].logical_start.char_offset <= char_off);
        para_list.insert(insert_pos, idx);

        id
    }

    /// Return all visual glyph boxes on `page_idx` in insertion order.
    pub fn entries_on_page(&self, page_idx: usize) -> Vec<&VisualGlyphBox> {
        if let Some(indices) = self.by_page.get(&page_idx) {
            indices.iter().map(|&i| &self.entries[i]).collect()
        } else {
            self.entries
                .iter()
                .filter(|e| e.page_idx == page_idx)
                .collect()
        }
    }

    /// Look up the visual glyph box containing `pos` (logical -> visual direction).
    pub fn lookup_logical(&self, pos: LogicalPos) -> Option<&VisualGlyphBox> {
        let key = (pos.section_idx, pos.para_idx);
        if let Some(indices) = self.by_para.get(&key) {
            for &idx in indices {
                let entry = &self.entries[idx];
                let start = entry.logical_start.char_offset;
                let end = start + entry.char_len;
                if pos.char_offset >= start && pos.char_offset <= end {
                    return Some(entry);
                }
            }
            return None;
        }
        self.entries.iter().find(|entry| {
            entry.logical_start.section_idx == pos.section_idx
                && entry.logical_start.para_idx == pos.para_idx
                && pos.char_offset >= entry.logical_start.char_offset
                && pos.char_offset <= entry.logical_start.char_offset + entry.char_len
        })
    }

    /// Return the exact visual caret rectangle `(page_idx, RectPx)` for a logical position.
    pub fn caret_rect_for_logical(&self, pos: LogicalPos) -> Option<(usize, RectPx)> {
        let entry = self.lookup_logical(pos)?;
        let local_idx = pos
            .char_offset
            .saturating_sub(entry.logical_start.char_offset)
            .min(entry.char_len);
        let cx = entry.x_for_char_index(local_idx);
        Some((
            entry.page_idx,
            crate::paint::rect_px(cx, entry.y, 1.0, entry.height),
        ))
    }

    /// Fast spatial hit-test on `page_idx` at `(x, y)` (visual -> logical direction).
    ///
    /// Prefers exact bounding-box hits; otherwise snaps to the closest glyph box on the page
    /// prioritizing horizontal proximity within the same visual line band.
    pub fn hit_test(&self, page_idx: usize, x: f64, y: f64) -> Option<HitTestResult> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let candidates = self.entries_on_page(page_idx);
        if candidates.is_empty() {
            return None;
        }

        // First pass: check exact bounding box hits.
        for entry in &candidates {
            if x >= entry.x
                && x <= entry.x + entry.width
                && y >= entry.y
                && y <= entry.y + entry.height
            {
                let local_idx = entry.char_index_for_x(x);
                let caret_x = entry.x_for_char_index(local_idx);
                return Some(HitTestResult {
                    source_id: entry.id,
                    page_idx,
                    logical_pos: LogicalPos::new(
                        entry.logical_start.section_idx,
                        entry.logical_start.para_idx,
                        entry.logical_start.char_offset + local_idx,
                    ),
                    char_index_in_run: local_idx,
                    caret_x,
                    top_y: entry.y,
                    height: entry.height,
                    distance_px: 0.0,
                    exact_hit: true,
                });
            }
        }

        // Second pass: find nearest box by weighted Euclidean distance (vertical band weighted
        // slightly stronger than horizontal distance so clicking in a line margin hits that line).
        let mut best: Option<(&VisualGlyphBox, f64, f64)> = None;
        for entry in &candidates {
            let dx = if x < entry.x {
                entry.x - x
            } else if x > entry.x + entry.width {
                x - (entry.x + entry.width)
            } else {
                0.0
            };
            let dy = if y < entry.y {
                entry.y - y
            } else if y > entry.y + entry.height {
                y - (entry.y + entry.height)
            } else {
                0.0
            };
            let dist = dx.hypot(dy);
            let score = dx.hypot(dy * 2.0);
            if best.is_none_or(|(_, best_score, _)| score < best_score) {
                best = Some((entry, score, dist));
            }
        }

        let (entry, _, distance_px) = best?;
        let local_idx = entry.char_index_for_x(x);
        let caret_x = entry.x_for_char_index(local_idx);
        Some(HitTestResult {
            source_id: entry.id,
            page_idx,
            logical_pos: LogicalPos::new(
                entry.logical_start.section_idx,
                entry.logical_start.para_idx,
                entry.logical_start.char_offset + local_idx,
            ),
            char_index_in_run: local_idx,
            caret_x,
            top_y: entry.y,
            height: entry.height,
            distance_px,
            exact_hit: false,
        })
    }

    /// Compute ordered highlight rectangles spanning logical range `[start, end)` (reversed ranges
    /// are automatically normalized). Supports single-run, multi-line, multi-paragraph, and
    /// multi-page selections.
    pub fn selection_rects(&self, start: LogicalPos, end: LogicalPos) -> Vec<SelectionRect> {
        if start == end {
            return Vec::new();
        }
        let (lo, hi) = if start < end {
            (start, end)
        } else {
            (end, start)
        };

        let mut matching: Vec<(&VisualGlyphBox, usize, usize)> = Vec::new();
        for entry in &self.entries {
            let e_start = entry.logical_start;
            let e_end = entry.logical_end();
            if e_end <= lo || e_start >= hi {
                continue;
            }
            let slice_lo = if lo > e_start {
                lo.char_offset.saturating_sub(e_start.char_offset)
            } else {
                0
            };
            let slice_hi = if hi < e_end {
                hi.char_offset.saturating_sub(e_start.char_offset)
            } else {
                entry.char_len
            };
            if slice_hi > slice_lo {
                matching.push((entry, slice_lo, slice_hi));
            }
        }

        matching.sort_by_key(|(e, _, _)| (e.page_idx, e.logical_start));

        matching
            .into_iter()
            .map(|(entry, slice_lo, slice_hi)| {
                let (sx, sw) = entry.visual_slice(slice_lo, slice_hi);
                SelectionRect {
                    page_idx: entry.page_idx,
                    x: sx,
                    y: entry.y,
                    width: sw,
                    height: entry.height,
                    baseline_y: entry.baseline_y,
                    source_id: entry.id,
                }
            })
            .collect()
    }

    /// Extract the logical UTF-8 text covered by `[start, end)` for copy/paste and accessibility.
    pub fn extract_text(&self, start: LogicalPos, end: LogicalPos) -> String {
        if start == end {
            return String::new();
        }
        let (lo, hi) = if start < end {
            (start, end)
        } else {
            (end, start)
        };

        let mut matching: Vec<(&VisualGlyphBox, usize, usize)> = Vec::new();
        for entry in &self.entries {
            let e_start = entry.logical_start;
            let e_end = entry.logical_end();
            if e_end <= lo || e_start >= hi {
                continue;
            }
            let slice_lo = if lo > e_start {
                lo.char_offset.saturating_sub(e_start.char_offset)
            } else {
                0
            };
            let slice_hi = if hi < e_end {
                hi.char_offset.saturating_sub(e_start.char_offset)
            } else {
                entry.char_len
            };
            if slice_hi > slice_lo {
                matching.push((entry, slice_lo, slice_hi));
            }
        }
        matching.sort_by_key(|(e, _, _)| e.logical_start);

        let mut out = String::new();
        let mut prev_para: Option<(usize, usize)> = None;
        for (entry, slice_lo, slice_hi) in matching {
            let cur_para = (
                entry.logical_start.section_idx,
                entry.logical_start.para_idx,
            );
            if let Some(prev) = prev_para
                && prev != cur_para
            {
                out.push('\n');
            }
            for ch in entry.text.chars().skip(slice_lo).take(slice_hi - slice_lo) {
                out.push(ch);
            }
            prev_para = Some(cur_para);
        }
        out
    }
}
