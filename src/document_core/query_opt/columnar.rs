//! Structure-of-Arrays (SoA) Columnar Document Store, Vectorized 64-Row Filter Pushdown,
//! and Equi-Depth [`SelectivityHistogram`] Catalog.

use crate::document_core::query_opt::range_index::pt_to_q4;
use crate::document_core::query_opt::roaring::RoaringBitSet;
use crate::model::Alignment;
use serde::{Deserialize, Serialize};

/// Bit-packed style & structural metadata flags stored in [`DocumentColumns::style_flags`].
pub mod style_flags {
    use crate::model::Alignment;

    pub const FLAG_BOLD: u32 = 1 << 0;
    pub const FLAG_ITALIC: u32 = 1 << 1;
    pub const FLAG_UNDERLINE: u32 = 1 << 2;
    pub const FLAG_STRIKEOUT: u32 = 1 << 3;
    pub const FLAG_IN_TABLE: u32 = 1 << 4;
    pub const FLAG_HAS_TABLE: u32 = 1 << 5;
    pub const FLAG_HAS_EQUATION: u32 = 1 << 6;
    pub const FLAG_HAS_PICTURE: u32 = 1 << 7;
    pub const FLAG_HAS_FOOTNOTE: u32 = 1 << 8;
    pub const FLAG_HAS_FIELD: u32 = 1 << 9;
    pub const FLAG_HAS_HYPERLINK: u32 = 1 << 10;
    pub const FLAG_HAS_SHAPE: u32 = 1 << 11;
    pub const FLAG_HAS_CHART: u32 = 1 << 12;
    pub const FLAG_IS_HEADING: u32 = 1 << 13;

    pub const ALIGN_SHIFT: u32 = 16;
    pub const ALIGN_MASK: u32 = 0b111 << ALIGN_SHIFT;

    pub const HEADING_SHIFT: u32 = 20;
    pub const HEADING_MASK: u32 = 0xF << HEADING_SHIFT;
    pub const HEADING_NONE_NIBBLE: u32 = 0xF;

    #[inline]
    pub const fn encode_alignment(a: Alignment) -> u32 {
        let code = match a {
            Alignment::Justify => 0,
            Alignment::Left => 1,
            Alignment::Right => 2,
            Alignment::Center => 3,
            Alignment::Distribute => 4,
            Alignment::DistributeSpace => 5,
        };
        code << ALIGN_SHIFT
    }

    #[inline]
    pub const fn decode_alignment(flags: u32) -> Alignment {
        match (flags & ALIGN_MASK) >> ALIGN_SHIFT {
            1 => Alignment::Left,
            2 => Alignment::Right,
            3 => Alignment::Center,
            4 => Alignment::Distribute,
            5 => Alignment::DistributeSpace,
            _ => Alignment::Justify,
        }
    }

    #[inline]
    pub const fn encode_heading_nibble(level: Option<u8>) -> u32 {
        match level {
            Some(l) if l < 15 => (l as u32) << HEADING_SHIFT,
            _ => HEADING_NONE_NIBBLE << HEADING_SHIFT,
        }
    }
}

/// Cache-line-friendly Structure-of-Arrays (SoA) columnar storage for all indexed document entries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentColumns {
    pub section_ids: Vec<u16>,
    pub para_ids: Vec<u32>,
    /// Bit-packed bold/italic/underline/strike/in_table/has_eq/has_pic/has_fn/align/heading.
    pub style_flags: Vec<u32>,
    /// Minimum / primary font size in quarter-point units (`10.0 pt -> 40`).
    pub font_size_q4: Vec<u16>,
    /// Maximum font size in quarter-point units within the entry.
    pub font_size_max_q4: Vec<u16>,
    /// Plain-text Unicode character count.
    pub char_counts: Vec<u32>,
    /// 0-based first and last page (`u32::MAX` when no layout is attached).
    pub page_first: Vec<u32>,
    pub page_last: Vec<u32>,
    /// Owning / enclosing table dimensions (`0` when not table-related).
    pub table_rows: Vec<u16>,
    pub table_cols: Vec<u16>,
    /// Paragraph style ID.
    pub style_ids: Vec<u16>,
    /// Outline heading level (`u8::MAX` = non-heading).
    pub heading_levels: Vec<u8>,
    /// `(byte_offset, byte_len)` slice into [`Self::text_arena`].
    pub text_offsets: Vec<(u32, u32)>,
    /// Single contiguous UTF-8 text arena avoiding per-entry heap fragmentation.
    pub text_arena: String,
    /// `(byte_offset, byte_len)` slice into [`Self::text_lower_arena`].
    pub text_lower_offsets: Vec<(u32, u32)>,
    /// Contiguous lowercase UTF-8 text arena for fast residual matching.
    pub text_lower_arena: String,
    /// Human-readable location tags (`s0:pi=3`, `s0:pi=4:tbl=0:r1c2`, ...).
    pub locations: Vec<String>,
    /// Optional `(table_idx, row_idx, col_idx)` for table cell entries.
    pub table_cells: Vec<Option<(usize, usize, usize)>>,
}

/// Fused columnar filter evaluated directly over [`DocumentColumns`] arrays in 64-row batches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnarFilter {
    /// Every bit set here MUST be `1` in `style_flags[i]`.
    pub required_flags: u32,
    /// Every bit set here MUST be `0` in `style_flags[i]`.
    pub forbidden_flags: u32,
    pub section_id: Option<u16>,
    pub alignment: Option<Alignment>,
    pub style_id: Option<u16>,
    pub font_size_q4_range: Option<(u16, u16)>,
    pub char_count_range: Option<(u32, u32)>,
    pub page_range: Option<(u32, u32)>,
    pub table_rows_range: Option<(u16, u16)>,
    pub table_cols_range: Option<(u16, u16)>,
    pub heading_level_range: Option<(u8, u8)>,
}

impl ColumnarFilter {
    pub fn is_empty(&self) -> bool {
        self.required_flags == 0
            && self.forbidden_flags == 0
            && self.section_id.is_none()
            && self.alignment.is_none()
            && self.style_id.is_none()
            && self.font_size_q4_range.is_none()
            && self.char_count_range.is_none()
            && self.page_range.is_none()
            && self.table_rows_range.is_none()
            && self.table_cols_range.is_none()
            && self.heading_level_range.is_none()
    }

    pub fn is_contradictory(&self) -> bool {
        if (self.required_flags & self.forbidden_flags) != 0 {
            return true;
        }
        if let Some((lo, hi)) = self.font_size_q4_range
            && lo > hi
        {
            return true;
        }
        if let Some((lo, hi)) = self.char_count_range
            && lo > hi
        {
            return true;
        }
        if let Some((lo, hi)) = self.page_range
            && lo > hi
        {
            return true;
        }
        if let Some((lo, hi)) = self.table_rows_range
            && lo > hi
        {
            return true;
        }
        if let Some((lo, hi)) = self.table_cols_range
            && lo > hi
        {
            return true;
        }
        if let Some((lo, hi)) = self.heading_level_range
            && lo > hi
        {
            return true;
        }
        false
    }

    /// Merges `other` into `self` conjunctively; returns `false` if a static contradiction arises.
    pub fn merge_and(&mut self, other: &Self) -> bool {
        self.required_flags |= other.required_flags;
        self.forbidden_flags |= other.forbidden_flags;
        if (self.required_flags & self.forbidden_flags) != 0 {
            return false;
        }
        if let Some(s) = other.section_id {
            if let Some(prev) = self.section_id
                && prev != s
            {
                return false;
            }
            self.section_id = Some(s);
        }
        if let Some(a) = other.alignment {
            if let Some(prev) = self.alignment
                && prev != a
            {
                return false;
            }
            self.alignment = Some(a);
        }
        if let Some(sid) = other.style_id {
            if let Some(prev) = self.style_id
                && prev != sid
            {
                return false;
            }
            self.style_id = Some(sid);
        }
        if let Some((lo, hi)) = other.font_size_q4_range {
            let (nlo, nhi) = match self.font_size_q4_range {
                Some((a, b)) => (a.max(lo), b.min(hi)),
                None => (lo, hi),
            };
            if nlo > nhi {
                return false;
            }
            self.font_size_q4_range = Some((nlo, nhi));
        }
        if let Some((lo, hi)) = other.char_count_range {
            let (nlo, nhi) = match self.char_count_range {
                Some((a, b)) => (a.max(lo), b.min(hi)),
                None => (lo, hi),
            };
            if nlo > nhi {
                return false;
            }
            self.char_count_range = Some((nlo, nhi));
        }
        if let Some((lo, hi)) = other.page_range {
            let (nlo, nhi) = match self.page_range {
                Some((a, b)) => (a.max(lo), b.min(hi)),
                None => (lo, hi),
            };
            if nlo > nhi {
                return false;
            }
            self.page_range = Some((nlo, nhi));
        }
        if let Some((lo, hi)) = other.table_rows_range {
            let (nlo, nhi) = match self.table_rows_range {
                Some((a, b)) => (a.max(lo), b.min(hi)),
                None => (lo, hi),
            };
            if nlo > nhi {
                return false;
            }
            self.table_rows_range = Some((nlo, nhi));
        }
        if let Some((lo, hi)) = other.table_cols_range {
            let (nlo, nhi) = match self.table_cols_range {
                Some((a, b)) => (a.max(lo), b.min(hi)),
                None => (lo, hi),
            };
            if nlo > nhi {
                return false;
            }
            self.table_cols_range = Some((nlo, nhi));
        }
        if let Some((lo, hi)) = other.heading_level_range {
            let (nlo, nhi) = match self.heading_level_range {
                Some((a, b)) => (a.max(lo), b.min(hi)),
                None => (lo, hi),
            };
            if nlo > nhi {
                return false;
            }
            self.heading_level_range = Some((nlo, nhi));
        }
        true
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if (self.required_flags & style_flags::FLAG_BOLD) != 0 {
            parts.push("bold=true".to_string());
        }
        if (self.forbidden_flags & style_flags::FLAG_BOLD) != 0 {
            parts.push("bold=false".to_string());
        }
        if (self.required_flags & style_flags::FLAG_ITALIC) != 0 {
            parts.push("italic=true".to_string());
        }
        if (self.forbidden_flags & style_flags::FLAG_ITALIC) != 0 {
            parts.push("italic=false".to_string());
        }
        if (self.required_flags & style_flags::FLAG_UNDERLINE) != 0 {
            parts.push("underline=true".to_string());
        }
        if (self.required_flags & style_flags::FLAG_STRIKEOUT) != 0 {
            parts.push("strikeout=true".to_string());
        }
        if (self.required_flags & style_flags::FLAG_IN_TABLE) != 0 {
            parts.push("in_table=true".to_string());
        }
        if (self.forbidden_flags & style_flags::FLAG_IN_TABLE) != 0 {
            parts.push("in_table=false".to_string());
        }
        if (self.required_flags & style_flags::FLAG_HAS_EQUATION) != 0 {
            parts.push("has_eq=true".to_string());
        }
        if (self.required_flags & style_flags::FLAG_HAS_PICTURE) != 0 {
            parts.push("has_pic=true".to_string());
        }
        if (self.required_flags & style_flags::FLAG_HAS_FOOTNOTE) != 0 {
            parts.push("has_fn=true".to_string());
        }
        if let Some(s) = self.section_id {
            parts.push(format!("sec={s}"));
        }
        if let Some(a) = self.alignment {
            parts.push(format!("align={a:?}"));
        }
        if let Some((lo, hi)) = self.font_size_q4_range {
            parts.push(format!(
                "font_pt={:.2}..={:.2}",
                lo as f64 / 4.0,
                hi as f64 / 4.0
            ));
        }
        if let Some((lo, hi)) = self.char_count_range {
            parts.push(format!("chars={lo}..={hi}"));
        }
        if let Some((lo, hi)) = self.page_range {
            parts.push(format!("pages={lo}..={hi}"));
        }
        if let Some((lo, hi)) = self.table_rows_range {
            parts.push(format!("tbl_rows={lo}..={hi}"));
        }
        if let Some((lo, hi)) = self.table_cols_range {
            parts.push(format!("tbl_cols={lo}..={hi}"));
        }
        if let Some((lo, hi)) = self.heading_level_range {
            parts.push(format!("heading={lo}..={hi}"));
        }
        if parts.is_empty() {
            "*".to_string()
        } else {
            parts.join(" & ")
        }
    }
}

/// Parameters for appending a single row into [`DocumentColumns`].
pub struct ColumnarRowInput<'a> {
    pub section_id: u16,
    pub para_id: u32,
    pub style_flags: u32,
    pub font_size_min_pt: f64,
    pub font_size_max_pt: f64,
    pub table_rows: u16,
    pub table_cols: u16,
    pub style_id: u16,
    pub heading_level: Option<u8>,
    pub text: &'a str,
    pub text_lower: &'a str,
    pub location: String,
    pub table_cell: Option<(usize, usize, usize)>,
}

impl DocumentColumns {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.para_ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.para_ids.is_empty()
    }

    pub fn push_row(&mut self, row: ColumnarRowInput<'_>) -> u32 {
        let id = self.para_ids.len() as u32;
        self.section_ids.push(row.section_id);
        self.para_ids.push(row.para_id);
        self.style_flags.push(row.style_flags);
        self.font_size_q4
            .push(pt_to_q4(row.font_size_min_pt).min(u16::MAX as u32) as u16);
        self.font_size_max_q4
            .push(pt_to_q4(row.font_size_max_pt).min(u16::MAX as u32) as u16);
        self.char_counts.push(row.text.chars().count() as u32);
        self.page_first.push(u32::MAX);
        self.page_last.push(u32::MAX);
        self.table_rows.push(row.table_rows);
        self.table_cols.push(row.table_cols);
        self.style_ids.push(row.style_id);
        self.heading_levels
            .push(row.heading_level.unwrap_or(u8::MAX));

        let t_off = self.text_arena.len() as u32;
        self.text_arena.push_str(row.text);
        self.text_offsets.push((t_off, row.text.len() as u32));

        let tl_off = self.text_lower_arena.len() as u32;
        self.text_lower_arena.push_str(row.text_lower);
        self.text_lower_offsets
            .push((tl_off, row.text_lower.len() as u32));

        self.locations.push(row.location);
        self.table_cells.push(row.table_cell);
        id
    }

    #[inline]
    pub fn text(&self, entry_id: usize) -> &str {
        let (off, len) = self.text_offsets[entry_id];
        let start = off as usize;
        &self.text_arena[start..(start + len as usize)]
    }

    #[inline]
    pub fn text_lower(&self, entry_id: usize) -> &str {
        let (off, len) = self.text_lower_offsets[entry_id];
        let start = off as usize;
        &self.text_lower_arena[start..(start + len as usize)]
    }

    /// Evaluates `filter` on a single row index `idx` in O(1) cache-local reads.
    #[inline]
    pub fn matches_row(&self, idx: usize, filter: &ColumnarFilter) -> bool {
        let flags = self.style_flags[idx];
        if (flags & filter.required_flags) != filter.required_flags {
            return false;
        }
        if (flags & filter.forbidden_flags) != 0 {
            return false;
        }
        if let Some(sec) = filter.section_id
            && self.section_ids[idx] != sec
        {
            return false;
        }
        if let Some(align) = filter.alignment
            && (flags & style_flags::ALIGN_MASK) != style_flags::encode_alignment(align)
        {
            return false;
        }
        if let Some(sid) = filter.style_id
            && self.style_ids[idx] != sid
        {
            return false;
        }
        if let Some((lo, hi)) = filter.font_size_q4_range {
            // Entry matches if its [min_q4..=max_q4] interval overlaps [lo..=hi]
            if self.font_size_max_q4[idx] < lo || self.font_size_q4[idx] > hi {
                return false;
            }
        }
        if let Some((lo, hi)) = filter.char_count_range {
            let cc = self.char_counts[idx];
            if cc < lo || cc > hi {
                return false;
            }
        }
        if let Some((lo, hi)) = filter.page_range {
            let p0 = self.page_first[idx];
            let p1 = self.page_last[idx];
            if p0 == u32::MAX || p1 < lo || p0 > hi {
                return false;
            }
        }
        if let Some((lo, hi)) = filter.table_rows_range {
            let r = self.table_rows[idx];
            if r < lo || r > hi {
                return false;
            }
        }
        if let Some((lo, hi)) = filter.table_cols_range {
            let c = self.table_cols[idx];
            if c < lo || c > hi {
                return false;
            }
        }
        if let Some((lo, hi)) = filter.heading_level_range {
            let hl = self.heading_levels[idx];
            if hl == u8::MAX || hl < lo || hl > hi {
                return false;
            }
        }
        true
    }

    /// Vectorized 64-element batch filter evaluation producing a 64-bit selection mask.
    ///
    /// Processes each active column in tight contiguous slices so LLVM auto-vectorization
    /// and L1 prefetcher run at full bandwidth, short-circuiting as soon as `mask == 0`.
    pub fn eval_batch_64(&self, start: usize, len: usize, filter: &ColumnarFilter) -> u64 {
        let count = len.min(64).min(self.len().saturating_sub(start));
        if count == 0 || filter.is_contradictory() {
            return 0;
        }
        let end = start + count;
        let mut mask: u64 = if count == 64 {
            u64::MAX
        } else {
            (1u64 << count) - 1
        };

        // 1. Style/structural bitmask flags
        let req = filter.required_flags;
        let forb = filter.forbidden_flags;
        if req != 0 || forb != 0 || filter.alignment.is_some() {
            let align_bits = filter.alignment.map(style_flags::encode_alignment);
            let slice = &self.style_flags[start..end];
            let mut m = 0u64;
            for (i, &f) in slice.iter().enumerate() {
                let ok_req = (f & req) == req;
                let ok_forb = (f & forb) == 0;
                let ok_align = match align_bits {
                    Some(ab) => (f & style_flags::ALIGN_MASK) == ab,
                    None => true,
                };
                if ok_req && ok_forb && ok_align {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 2. Section ID
        if let Some(sec) = filter.section_id {
            let slice = &self.section_ids[start..end];
            let mut m = 0u64;
            for (i, &s) in slice.iter().enumerate() {
                if s == sec {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 3. Style ID
        if let Some(sid) = filter.style_id {
            let slice = &self.style_ids[start..end];
            let mut m = 0u64;
            for (i, &s) in slice.iter().enumerate() {
                if s == sid {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 4. Font size quarter-pt range
        if let Some((lo, hi)) = filter.font_size_q4_range {
            let mins = &self.font_size_q4[start..end];
            let maxs = &self.font_size_max_q4[start..end];
            let mut m = 0u64;
            for i in 0..count {
                if maxs[i] >= lo && mins[i] <= hi {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 5. Character count range
        if let Some((lo, hi)) = filter.char_count_range {
            let slice = &self.char_counts[start..end];
            let mut m = 0u64;
            for (i, &c) in slice.iter().enumerate() {
                if c >= lo && c <= hi {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 6. Page range
        if let Some((lo, hi)) = filter.page_range {
            let p0 = &self.page_first[start..end];
            let p1 = &self.page_last[start..end];
            let mut m = 0u64;
            for i in 0..count {
                if p0[i] != u32::MAX && p1[i] >= lo && p0[i] <= hi {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 7. Table rows range
        if let Some((lo, hi)) = filter.table_rows_range {
            let slice = &self.table_rows[start..end];
            let mut m = 0u64;
            for (i, &r) in slice.iter().enumerate() {
                if r >= lo && r <= hi {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 8. Table cols range
        if let Some((lo, hi)) = filter.table_cols_range {
            let slice = &self.table_cols[start..end];
            let mut m = 0u64;
            for (i, &c) in slice.iter().enumerate() {
                if c >= lo && c <= hi {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
            if mask == 0 {
                return 0;
            }
        }

        // 9. Heading level range
        if let Some((lo, hi)) = filter.heading_level_range {
            let slice = &self.heading_levels[start..end];
            let mut m = 0u64;
            for (i, &h) in slice.iter().enumerate() {
                if h != u8::MAX && h >= lo && h <= hi {
                    m |= 1u64 << i;
                }
            }
            mask &= m;
        }

        mask
    }

    /// Scans the entire columnar store in 64-row vectorized batches into a [`RoaringBitSet`].
    pub fn scan_all(&self, filter: &ColumnarFilter) -> RoaringBitSet {
        let total = self.len();
        if total == 0 || filter.is_contradictory() {
            return RoaringBitSet::new();
        }
        if filter.is_empty() {
            return RoaringBitSet::all_ones(total as u32);
        }
        let mut out = RoaringBitSet::new();
        let mut start = 0usize;
        while start < total {
            let mut mask = self.eval_batch_64(start, 64, filter);
            while mask != 0 {
                let tz = mask.trailing_zeros() as usize;
                out.insert((start + tz) as u32);
                mask &= mask - 1;
            }
            start += 64;
        }
        out.optimize();
        out
    }

    /// Pushes a fused [`ColumnarFilter`] directly down onto an existing candidate [`RoaringBitSet`].
    pub fn filter_candidates(
        &self,
        candidates: &RoaringBitSet,
        filter: &ColumnarFilter,
    ) -> RoaringBitSet {
        if candidates.is_empty() || filter.is_contradictory() {
            return RoaringBitSet::new();
        }
        if filter.is_empty() {
            return candidates.clone();
        }
        let mut out = RoaringBitSet::new();
        let total = self.len();
        for id in candidates.iter() {
            let idx = id as usize;
            if idx < total && self.matches_row(idx, filter) {
                out.insert(id);
            }
        }
        out
    }

    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.section_ids.capacity() * 2
            + self.para_ids.capacity() * 4
            + self.style_flags.capacity() * 4
            + self.font_size_q4.capacity() * 2
            + self.font_size_max_q4.capacity() * 2
            + self.char_counts.capacity() * 4
            + self.page_first.capacity() * 4
            + self.page_last.capacity() * 4
            + self.table_rows.capacity() * 2
            + self.table_cols.capacity() * 2
            + self.style_ids.capacity() * 2
            + self.heading_levels.capacity()
            + self.text_offsets.capacity() * 8
            + self.text_arena.capacity()
            + self.text_lower_offsets.capacity() * 8
            + self.text_lower_arena.capacity()
            + self.locations.iter().map(String::capacity).sum::<usize>()
            + self.table_cells.capacity() * std::mem::size_of::<Option<(usize, usize, usize)>>()
    }
}

/// Single bucket in an equi-depth [`SelectivityHistogram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistogramBucket {
    pub min_val: u64,
    pub max_val: u64,
    pub count: u64,
    pub distinct: u64,
}

/// Equi-depth histogram for cardinality & selectivity estimation over numeric columns.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SelectivityHistogram {
    pub buckets: Vec<HistogramBucket>,
    pub total_count: u64,
    pub min_val: u64,
    pub max_val: u64,
}

impl SelectivityHistogram {
    pub const DEFAULT_BUCKETS: usize = 32;

    /// Builds an equi-depth histogram from an unsorted slice of `u64` column values.
    pub fn build(values: &[u64], max_buckets: usize) -> Self {
        if values.is_empty() {
            return Self::default();
        }
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let total = sorted.len();
        let n_buckets = max_buckets.max(1).min(total);
        let mut buckets = Vec::with_capacity(n_buckets);

        for b in 0..n_buckets {
            let start = (b * total) / n_buckets;
            let end = ((b + 1) * total) / n_buckets;
            if start >= end {
                continue;
            }
            let slice = &sorted[start..end];
            let mut distinct = 1u64;
            for pair in slice.windows(2) {
                if pair[0] != pair[1] {
                    distinct += 1;
                }
            }
            buckets.push(HistogramBucket {
                min_val: slice[0],
                max_val: slice[slice.len() - 1],
                count: slice.len() as u64,
                distinct,
            });
        }

        Self {
            buckets,
            total_count: total as u64,
            min_val: sorted[0],
            max_val: sorted[total - 1],
        }
    }

    /// Estimates equality selectivity `P(col == val)` in `[0.0, 1.0]`.
    pub fn estimate_eq(&self, val: u64) -> f64 {
        if self.total_count == 0 || val < self.min_val || val > self.max_val {
            return 0.0;
        }
        let mut est_rows = 0.0_f64;
        for b in &self.buckets {
            if val >= b.min_val && val <= b.max_val {
                est_rows += (b.count as f64) / (b.distinct.max(1) as f64);
            }
        }
        (est_rows / self.total_count as f64).clamp(0.0, 1.0)
    }

    /// Estimates range selectivity `P(lo <= col <= hi)` in `[0.0, 1.0]` with linear interpolation
    /// on boundary buckets and exact sums on interior buckets.
    pub fn estimate_range(&self, lo: u64, hi: u64) -> f64 {
        if self.total_count == 0 || lo > hi || hi < self.min_val || lo > self.max_val {
            return 0.0;
        }
        let mut est_rows = 0.0_f64;
        for b in &self.buckets {
            if b.max_val < lo || b.min_val > hi {
                continue;
            }
            if (b.min_val >= lo && b.max_val <= hi) || b.min_val == b.max_val {
                est_rows += b.count as f64;
            } else {
                let overlap_lo = lo.max(b.min_val);
                let overlap_hi = hi.min(b.max_val);
                let span = (b.max_val - b.min_val) as f64 + 1.0;
                let overlap = (overlap_hi - overlap_lo) as f64 + 1.0;
                let frac = (overlap / span).clamp(0.0, 1.0);
                est_rows += (b.count as f64) * frac;
            }
        }
        (est_rows / self.total_count as f64).clamp(0.0, 1.0)
    }

    /// Estimates row count matching `lo <= col <= hi`.
    pub fn estimate_rows_in_range(&self, lo: u64, hi: u64) -> u64 {
        (self.estimate_range(lo, hi) * (self.total_count as f64)).round() as u64
    }
}

/// Histogram statistics catalog maintained alongside [`DocumentColumns`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ColumnarStatsCatalog {
    pub total_entries: u64,
    pub font_size_q4_hist: SelectivityHistogram,
    pub char_count_hist: SelectivityHistogram,
    pub page_index_hist: SelectivityHistogram,
    pub table_rows_hist: SelectivityHistogram,
    pub table_cols_hist: SelectivityHistogram,
}

impl ColumnarStatsCatalog {
    pub fn build_from_columns(cols: &DocumentColumns) -> Self {
        let font_vals: Vec<u64> = cols.font_size_q4.iter().map(|&v| u64::from(v)).collect();
        let char_vals: Vec<u64> = cols.char_counts.iter().map(|&v| u64::from(v)).collect();
        let page_vals: Vec<u64> = cols
            .page_first
            .iter()
            .copied()
            .filter(|&p| p != u32::MAX)
            .map(u64::from)
            .collect();
        let tbl_row_vals: Vec<u64> = cols
            .table_rows
            .iter()
            .copied()
            .filter(|&r| r > 0)
            .map(u64::from)
            .collect();
        let tbl_col_vals: Vec<u64> = cols
            .table_cols
            .iter()
            .copied()
            .filter(|&c| c > 0)
            .map(u64::from)
            .collect();

        Self {
            total_entries: cols.len() as u64,
            font_size_q4_hist: SelectivityHistogram::build(
                &font_vals,
                SelectivityHistogram::DEFAULT_BUCKETS,
            ),
            char_count_hist: SelectivityHistogram::build(
                &char_vals,
                SelectivityHistogram::DEFAULT_BUCKETS,
            ),
            page_index_hist: SelectivityHistogram::build(
                &page_vals,
                SelectivityHistogram::DEFAULT_BUCKETS,
            ),
            table_rows_hist: SelectivityHistogram::build(
                &tbl_row_vals,
                SelectivityHistogram::DEFAULT_BUCKETS,
            ),
            table_cols_hist: SelectivityHistogram::build(
                &tbl_col_vals,
                SelectivityHistogram::DEFAULT_BUCKETS,
            ),
        }
    }
}
