//! Recursive Multi-Level Nested Table Intrinsic & Layout Solver (up to 8 levels).
//!
//! Provides:
//! - Arbitrary-depth recursive min/max intrinsic width and height propagation (depth-capped
//!   at [`MAX_ADV_NESTED_DEPTH`] = 8 with ancestor-stack cycle detection).
//! - Deterministic `Fx`-style 64-bit FNV-1a hash map ([`FnvHashMap`]) powering a bounded
//!   memoized constraint cache ([`NestedConstraintCache`]) keyed by quantized width budgets.
//! - Proportional column width distribution under generous, intermediate, and tight parent
//!   cell budgets with hard minimum column floors.
//! - Bottom-up row height propagation so outer parent rows automatically expand to fit
//!   arbitrarily deep inner nested tables, rotated cells, and multi-row spans.

use crate::model::table::{CellRotation, VerticalAlign};
use crate::renderer::table_layout::grid::CellPadding;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, Hasher};

use super::{TableMarginsPx, TableNodeId};

/// Maximum supported nested table recursion depth (`0` = root, `1..=8` = nested levels).
pub const MAX_ADV_NESTED_DEPTH: usize = 8;

/// Default hard floor for a single column width in pixels under extreme compression.
pub const DEFAULT_MIN_COL_WIDTH_PX: f64 = 12.0;

/// Default maximum cached entries per cache map inside [`NestedConstraintCache`].
pub const DEFAULT_CACHE_CAPACITY: usize = 4096;

/// Quantization granularity for width budgets in cache keys (`1/16 px`).
pub const WIDTH_QUANTIZATION_SCALE: f64 = 16.0;

const SOLVER_EPS: f64 = 1e-6;
const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;

// ─────────────────────────────────────────────────────────────────────────────
// Deterministic Fx/FNV-1a 64-bit HashMap (100% wasm32-safe, zero std::time)
// ─────────────────────────────────────────────────────────────────────────────

/// Fast deterministic 64-bit FNV-1a hasher for internal table constraint memoization.
#[derive(Debug, Clone)]
pub struct FnvHasher {
    state: u64,
}

impl Default for FnvHasher {
    #[inline]
    fn default() -> Self {
        Self {
            state: FNV64_OFFSET_BASIS,
        }
    }
}

impl FnvHasher {
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: FNV64_OFFSET_BASIS,
        }
    }

    #[inline]
    fn mix_byte(&mut self, byte: u8) {
        self.state ^= u64::from(byte);
        self.state = self.state.wrapping_mul(FNV64_PRIME);
    }

    #[inline]
    fn mix_u64(&mut self, word: u64) {
        self.state ^= word;
        self.state = self.state.wrapping_mul(FNV64_PRIME);
    }
}

impl Hasher for FnvHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.state
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.mix_byte(b);
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix_byte(i);
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.mix_u64(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix_u64(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix_u64(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix_u64(i as u64);
    }
}

/// Deterministic [`BuildHasher`] producing [`FnvHasher`] instances.
#[derive(Debug, Clone, Copy, Default)]
pub struct FnvBuildHasher;

impl BuildHasher for FnvBuildHasher {
    type Hasher = FnvHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FnvHasher::new()
    }
}

/// Type alias for a deterministic FNV-1a backed hash map.
pub type FnvHashMap<K, V> = HashMap<K, V, FnvBuildHasher>;

/// Create an empty [`FnvHashMap`].
#[inline]
pub fn new_fnv_map<K, V>() -> FnvHashMap<K, V> {
    HashMap::with_hasher(FnvBuildHasher)
}

/// Create an [`FnvHashMap`] with pre-allocated capacity.
#[inline]
pub fn fnv_map_with_capacity<K, V>(capacity: usize) -> FnvHashMap<K, V> {
    HashMap::with_capacity_and_hasher(capacity, FnvBuildHasher)
}

/// Quantize a floating-point pixel width into a deterministic integer key (`1/16 px` resolution).
#[inline]
pub fn quantize_width_px(width: f64) -> u64 {
    if !width.is_finite() || width <= 0.0 {
        return 0;
    }
    let scaled = (width * WIDTH_QUANTIZATION_SCALE).round();
    if scaled <= 0.0 {
        0
    } else if scaled >= (u64::MAX as f64) {
        u64::MAX
    } else {
        scaled as u64
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Memoized Constraint Cache
// ─────────────────────────────────────────────────────────────────────────────

/// Cache key for bottom-up intrinsic width/height measurements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IntrinsicCacheKey {
    pub node_id: TableNodeId,
    pub depth: u8,
    pub max_depth: u8,
}

/// Cache key for top-down budgeted nested table layout solutions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayoutCacheKey {
    pub node_id: TableNodeId,
    pub quantized_budget: u64,
    pub depth: u8,
    pub max_depth: u8,
    pub stretch_flag: u8,
}

/// Hit/miss/eviction telemetry for [`NestedConstraintCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NestedCacheStats {
    pub intrinsic_hits: u64,
    pub intrinsic_misses: u64,
    pub layout_hits: u64,
    pub layout_misses: u64,
    pub evictions: u64,
}

impl NestedCacheStats {
    /// Combined hit ratio across both intrinsic and layout caches (`0.0..=1.0`).
    pub fn hit_rate(&self) -> f64 {
        let hits = self.intrinsic_hits.saturating_add(self.layout_hits);
        let misses = self.intrinsic_misses.saturating_add(self.layout_misses);
        let total = hits.saturating_add(misses);
        if total == 0 {
            0.0
        } else {
            (hits as f64) / (total as f64)
        }
    }
}

/// Bounded deterministic memoization cache for nested table intrinsic bounds and layouts.
#[derive(Debug, Clone)]
pub struct NestedConstraintCache {
    intrinsic: FnvHashMap<IntrinsicCacheKey, IntrinsicSizeBounds>,
    intrinsic_order: Vec<IntrinsicCacheKey>,
    layout: FnvHashMap<LayoutCacheKey, SolvedNestedTable>,
    layout_order: Vec<LayoutCacheKey>,
    max_entries: usize,
    stats: NestedCacheStats,
}

impl Default for NestedConstraintCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CACHE_CAPACITY)
    }
}

impl NestedConstraintCache {
    /// Construct a cache with [`DEFAULT_CACHE_CAPACITY`] max entries per table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a cache bounded to `max_entries` per sub-cache (`>= 1`).
    pub fn with_capacity(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        let initial = cap.min(128);
        Self {
            intrinsic: fnv_map_with_capacity(initial),
            intrinsic_order: Vec::with_capacity(initial),
            layout: fnv_map_with_capacity(initial),
            layout_order: Vec::with_capacity(initial),
            max_entries: cap,
            stats: NestedCacheStats::default(),
        }
    }

    /// Look up cached intrinsic bounds for `key`.
    pub fn get_intrinsic(&mut self, key: IntrinsicCacheKey) -> Option<&IntrinsicSizeBounds> {
        if self.intrinsic.contains_key(&key) {
            self.stats.intrinsic_hits = self.stats.intrinsic_hits.saturating_add(1);
            self.intrinsic.get(&key)
        } else {
            self.stats.intrinsic_misses = self.stats.intrinsic_misses.saturating_add(1);
            None
        }
    }

    /// Insert intrinsic bounds, evicting the oldest entry if at capacity.
    pub fn insert_intrinsic(&mut self, key: IntrinsicCacheKey, value: IntrinsicSizeBounds) {
        if let Some(slot) = self.intrinsic.get_mut(&key) {
            *slot = value;
            return;
        }
        if self.intrinsic.len() >= self.max_entries && !self.intrinsic_order.is_empty() {
            let oldest = self.intrinsic_order.remove(0);
            self.intrinsic.remove(&oldest);
            self.stats.evictions = self.stats.evictions.saturating_add(1);
        }
        self.intrinsic_order.push(key);
        self.intrinsic.insert(key, value);
    }

    /// Look up a cached solved layout for `key`.
    pub fn get_layout(&mut self, key: LayoutCacheKey) -> Option<&SolvedNestedTable> {
        if self.layout.contains_key(&key) {
            self.stats.layout_hits = self.stats.layout_hits.saturating_add(1);
            self.layout.get(&key)
        } else {
            self.stats.layout_misses = self.stats.layout_misses.saturating_add(1);
            None
        }
    }

    /// Insert a solved layout, evicting the oldest entry if at capacity.
    pub fn insert_layout(&mut self, key: LayoutCacheKey, value: SolvedNestedTable) {
        if let Some(slot) = self.layout.get_mut(&key) {
            *slot = value;
            return;
        }
        if self.layout.len() >= self.max_entries && !self.layout_order.is_empty() {
            let oldest = self.layout_order.remove(0);
            self.layout.remove(&oldest);
            self.stats.evictions = self.stats.evictions.saturating_add(1);
        }
        self.layout_order.push(key);
        self.layout.insert(key, value);
    }

    /// Invalidate all cache entries associated with `node_id`.
    pub fn invalidate_node(&mut self, node_id: TableNodeId) {
        self.intrinsic.retain(|k, _| k.node_id != node_id);
        self.intrinsic_order.retain(|k| k.node_id != node_id);
        self.layout.retain(|k, _| k.node_id != node_id);
        self.layout_order.retain(|k| k.node_id != node_id);
    }

    /// Clear all cached entries and reset telemetry counters.
    pub fn clear(&mut self) {
        self.intrinsic.clear();
        self.intrinsic_order.clear();
        self.layout.clear();
        self.layout_order.clear();
        self.stats = NestedCacheStats::default();
    }

    /// Current hit/miss/eviction telemetry.
    pub const fn stats(&self) -> NestedCacheStats {
        self.stats
    }

    /// Total cached entries across both intrinsic and layout maps.
    pub fn len(&self) -> usize {
        self.intrinsic.len() + self.layout.len()
    }

    /// Returns `true` if both caches are empty.
    pub fn is_empty(&self) -> bool {
        self.intrinsic.is_empty() && self.layout.is_empty()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Error & Configuration Types
// ─────────────────────────────────────────────────────────────────────────────

/// Behavior when nesting depth exceeds `NestedSolverConfig::max_depth` or a cycle is encountered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DepthGuardPolicy {
    /// Gracefully truncate subtrees exceeding max depth and break cycles, recording them in results.
    #[default]
    Truncate,
    /// Return a hard [`NestedSolverError`] immediately.
    ReturnError,
}

/// Strategy for distributing multi-row `row_span > 1` height deficits across spanned rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RowHeightDistMode {
    /// Distribute deficit proportionally to current row heights (equal if all zero).
    #[default]
    Proportional,
    /// Add entire deficit to the final spanned row.
    LastSpannedRow,
    /// Split deficit equally across every spanned row.
    Equal,
}

/// Configuration for [`NestedTableSolver`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NestedSolverConfig {
    /// Maximum nested recursion depth (`1..=MAX_ADV_NESTED_DEPTH`, default `8`).
    pub max_depth: usize,
    /// Policy when exceeding `max_depth` or hitting an ancestor cycle.
    pub depth_policy: DepthGuardPolicy,
    /// Hard minimum width floor for any column under tight compression.
    pub min_col_width: f64,
    /// Default line height in px when estimating unwrapped/wrapped text blocks.
    pub default_line_height: f64,
    /// Vertical gap in px inserted between consecutive text/table blocks inside a cell.
    pub nested_block_gap: f64,
    /// When `true` and intrinsic `max_width < budget`, stretch columns up to `declared_width` or `budget`.
    pub stretch_to_budget: bool,
    /// Multi-row span deficit distribution mode.
    pub row_height_mode: RowHeightDistMode,
    /// Enable FNV constraint cache lookups & updates.
    pub enable_cache: bool,
    /// Capacity limit per sub-cache map.
    pub cache_capacity: usize,
}

impl Default for NestedSolverConfig {
    fn default() -> Self {
        Self {
            max_depth: MAX_ADV_NESTED_DEPTH,
            depth_policy: DepthGuardPolicy::Truncate,
            min_col_width: DEFAULT_MIN_COL_WIDTH_PX,
            default_line_height: 16.0,
            nested_block_gap: 4.0,
            stretch_to_budget: false,
            row_height_mode: RowHeightDistMode::Proportional,
            enable_cache: true,
            cache_capacity: DEFAULT_CACHE_CAPACITY,
        }
    }
}

impl NestedSolverConfig {
    /// Effective depth limit clamped safely to `[1, MAX_ADV_NESTED_DEPTH]`.
    pub fn effective_max_depth(&self) -> usize {
        self.max_depth.clamp(1, MAX_ADV_NESTED_DEPTH)
    }
}

/// Errors produced by [`NestedTableSolver`] when strict validation fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedSolverError {
    MaxDepthExceeded {
        node_id: TableNodeId,
        depth: usize,
        max_depth: usize,
    },
    CycleDetected {
        node_id: TableNodeId,
        ancestor_chain: Vec<TableNodeId>,
    },
    InvalidGrid {
        node_id: TableNodeId,
        reason: String,
    },
}

impl fmt::Display for NestedSolverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MaxDepthExceeded {
                node_id,
                depth,
                max_depth,
            } => write!(
                f,
                "nested table {node_id} reached depth {depth} exceeding max depth {max_depth}"
            ),
            Self::CycleDetected {
                node_id,
                ancestor_chain,
            } => write!(
                f,
                "nested table cycle detected at {node_id} (chain length {})",
                ancestor_chain.len()
            ),
            Self::InvalidGrid { node_id, reason } => {
                write!(f, "invalid grid for table {node_id}: {reason}")
            }
        }
    }
}

impl std::error::Error for NestedSolverError {}

// ─────────────────────────────────────────────────────────────────────────────
// Input Tree Model
// ─────────────────────────────────────────────────────────────────────────────

/// Intrinsic text demand for a paragraph or text block inside a table cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellTextDemand {
    /// Minimum unbreakable width (widest indivisible word or CJK character).
    pub min_width: f64,
    /// Unwrapped single-line natural width.
    pub max_width: f64,
    /// Visual line height in pixels.
    pub line_height: f64,
    /// Optional explicit pre-measured line heights (used when caller already shaped text).
    pub explicit_line_heights: Vec<f64>,
    /// Token/word widths for deterministic greedy line wrapping at arbitrary narrow widths.
    pub word_widths: Vec<f64>,
    /// Width of inter-word spaces in pixels.
    pub space_width: f64,
}

impl Default for CellTextDemand {
    fn default() -> Self {
        Self {
            min_width: 0.0,
            max_width: 0.0,
            line_height: 16.0,
            explicit_line_heights: Vec::new(),
            word_widths: Vec::new(),
            space_width: 4.0,
        }
    }
}

impl CellTextDemand {
    /// Estimate intrinsic bounds and breakable token widths from raw text and font size (`px`).
    ///
    /// CJK/Hangul ideographs break per-character (`~1.0 em`), while Latin/digit sequences form
    /// indivisible words (`~0.56 em` per char), matching Hancom/CSS word-wrap semantics.
    pub fn from_text(text: &str, font_size_px: f64) -> Self {
        let fs = font_size_px.max(4.0);
        let line_height = (fs * 1.45).max(fs + 2.0);
        let space_width = fs * 0.30;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Self {
                min_width: 0.0,
                max_width: 0.0,
                line_height,
                explicit_line_heights: Vec::new(),
                word_widths: Vec::new(),
                space_width,
            };
        }

        let mut word_widths = Vec::new();
        let mut current_word_w = 0.0_f64;
        let mut max_line_w = 0.0_f64;
        let mut cur_line_w = 0.0_f64;
        let mut min_w = 0.0_f64;

        let flush_word = |cw: &mut f64, ww: &mut Vec<f64>, mw: &mut f64| {
            if *cw > SOLVER_EPS {
                if *cw > *mw {
                    *mw = *cw;
                }
                ww.push(*cw);
                *cw = 0.0;
            }
        };

        for ch in trimmed.chars() {
            if ch == '\n' {
                flush_word(&mut current_word_w, &mut word_widths, &mut min_w);
                if cur_line_w > max_line_w {
                    max_line_w = cur_line_w;
                }
                cur_line_w = 0.0;
                continue;
            }
            if ch.is_whitespace() {
                flush_word(&mut current_word_w, &mut word_widths, &mut min_w);
                cur_line_w += space_width;
                continue;
            }
            if is_cjk_breakable_char(ch) {
                flush_word(&mut current_word_w, &mut word_widths, &mut min_w);
                let cw = fs * 0.98;
                if cw > min_w {
                    min_w = cw;
                }
                word_widths.push(cw);
                cur_line_w += cw;
            } else {
                let cw = if ch.is_ascii_uppercase() {
                    fs * 0.64
                } else if ch.is_ascii_digit() {
                    fs * 0.56
                } else {
                    fs * 0.54
                };
                current_word_w += cw;
                cur_line_w += cw;
            }
        }
        flush_word(&mut current_word_w, &mut word_widths, &mut min_w);
        if cur_line_w > max_line_w {
            max_line_w = cur_line_w;
        }

        Self {
            min_width: min_w,
            max_width: max_line_w.max(min_w),
            line_height,
            explicit_line_heights: Vec::new(),
            word_widths,
            space_width,
        }
    }

    /// Construct a fixed-dimension text block with `line_count` uniform lines.
    pub fn fixed_lines(
        min_width: f64,
        max_width: f64,
        line_height: f64,
        line_count: usize,
    ) -> Self {
        let lh = line_height.max(1.0);
        let min_w = min_width.max(0.0);
        let max_w = max_width.max(min_w);
        Self {
            min_width: min_w,
            max_width: max_w,
            line_height: lh,
            explicit_line_heights: vec![lh; line_count],
            word_widths: Vec::new(),
            space_width: 4.0,
        }
    }

    /// Compute the exact per-line heights when wrapped into `available_width` pixels.
    pub fn line_heights_for_width(&self, available_width: f64) -> Vec<f64> {
        if !self.explicit_line_heights.is_empty() {
            if available_width <= SOLVER_EPS || self.max_width <= available_width + SOLVER_EPS {
                return self.explicit_line_heights.clone();
            }
            // Scale line count proportionally if explicit lines must wrap tighter.
            let ratio = (self.max_width / available_width.max(1.0)).ceil() as usize;
            let base_lines = self.explicit_line_heights.len();
            let total_lines = base_lines.saturating_mul(ratio.max(1)).min(4096);
            return vec![self.line_height.max(1.0); total_lines];
        }

        if self.max_width <= SOLVER_EPS && self.word_widths.is_empty() {
            return Vec::new();
        }

        let lh = self.line_height.max(1.0);
        let avail = available_width.max(self.min_width.max(1.0));

        if !self.word_widths.is_empty() {
            let mut lines = 1usize;
            let mut cursor = 0.0_f64;
            for (i, &w) in self.word_widths.iter().enumerate() {
                let gap = if i > 0 && cursor > SOLVER_EPS {
                    self.space_width
                } else {
                    0.0
                };
                if cursor > SOLVER_EPS && cursor + gap + w > avail + SOLVER_EPS {
                    lines = lines.saturating_add(1);
                    cursor = w;
                } else {
                    cursor += gap + w;
                }
            }
            return vec![lh; lines];
        }

        let estimated = (self.max_width / avail).ceil().max(1.0) as usize;
        vec![lh; estimated.min(4096)]
    }

    /// Compute total wrapped block height at `available_width` pixels.
    pub fn height_for_width(&self, available_width: f64) -> f64 {
        self.line_heights_for_width(available_width)
            .into_iter()
            .sum()
    }
}

#[inline]
fn is_cjk_breakable_char(ch: char) -> bool {
    let cp = ch as u32;
    (0xAC00..=0xD7A3).contains(&cp) // Hangul syllables
        || (0x1100..=0x11FF).contains(&cp) // Hangul Jamo
        || (0x3130..=0x318F).contains(&cp) // Hangul Compat Jamo
        || (0x4E00..=0x9FFF).contains(&cp) // CJK Unified Ideographs
        || (0x3040..=0x30FF).contains(&cp) // Hiragana / Katakana
        || (0xFF00..=0xFFEF).contains(&cp) // Fullwidth forms
}

/// Complete cell descriptor inside a [`NestedTableNode`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestedCellSpec {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub padding: CellPadding,
    pub declared_width: Option<f64>,
    pub declared_height: f64,
    pub is_header: bool,
    pub cant_split: bool,
    pub vertical_align: VerticalAlign,
    pub rotation: CellRotation,
    pub text_blocks: Vec<CellTextDemand>,
    pub nested_tables: Vec<NestedTableNode>,
    pub numeric_value: Option<f64>,
}

impl NestedCellSpec {
    /// Construct a plain text cell at `(row, col)` with standard Hancom inner margins.
    pub fn simple_text(
        cell_index: usize,
        row: usize,
        col: usize,
        text: &str,
        font_size_px: f64,
    ) -> Self {
        Self {
            cell_index,
            origin_row: row,
            origin_col: col,
            row_span: 1,
            col_span: 1,
            padding: CellPadding::new(6.0, 6.0, 4.0, 4.0),
            declared_width: None,
            declared_height: 0.0,
            is_header: row == 0,
            cant_split: false,
            vertical_align: VerticalAlign::Center,
            rotation: CellRotation::Deg0,
            text_blocks: vec![CellTextDemand::from_text(text, font_size_px)],
            nested_tables: Vec::new(),
            numeric_value: None,
        }
    }

    /// Construct a cell hosting a nested child table.
    pub fn with_nested_table(
        cell_index: usize,
        row: usize,
        col: usize,
        child: NestedTableNode,
    ) -> Self {
        Self {
            cell_index,
            origin_row: row,
            origin_col: col,
            row_span: 1,
            col_span: 1,
            padding: CellPadding::new(6.0, 6.0, 4.0, 4.0),
            declared_width: None,
            declared_height: 0.0,
            is_header: false,
            cant_split: false,
            vertical_align: VerticalAlign::Top,
            rotation: CellRotation::Deg0,
            text_blocks: Vec::new(),
            nested_tables: vec![child],
            numeric_value: None,
        }
    }

    /// Exclusive ending row index (`origin_row + row_span.max(1)`).
    #[inline]
    pub const fn end_row(&self) -> usize {
        self.origin_row + if self.row_span == 0 { 1 } else { self.row_span }
    }

    /// Exclusive ending column index (`origin_col + col_span.max(1)`).
    #[inline]
    pub const fn end_col(&self) -> usize {
        self.origin_col + if self.col_span == 0 { 1 } else { self.col_span }
    }

    /// Returns `true` if the cell uses 90° or 270° rotated text axes.
    #[inline]
    pub const fn is_rotated_quarter_turn(&self) -> bool {
        let deg = self.rotation.degrees().rem_euclid(360);
        deg == 90 || deg == 270
    }
}

/// Tree node describing a table and its arbitrarily nested child tables.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestedTableNode {
    pub id: TableNodeId,
    pub col_count: usize,
    pub row_count: usize,
    pub cell_spacing: f64,
    pub outer_margin: TableMarginsPx,
    pub declared_width: Option<f64>,
    pub col_explicit_widths: Vec<Option<f64>>,
    pub cells: Vec<NestedCellSpec>,
    pub cant_split_rows: Vec<bool>,
    pub header_row_count: usize,
}

impl NestedTableNode {
    /// Construct an empty grid skeleton ready for cell population.
    pub fn new(id: TableNodeId, row_count: usize, col_count: usize) -> Self {
        Self {
            id,
            col_count: col_count.max(1),
            row_count,
            cell_spacing: 0.0,
            outer_margin: TableMarginsPx::ZERO,
            declared_width: None,
            col_explicit_widths: vec![None; col_count.max(1)],
            cells: Vec::new(),
            cant_split_rows: vec![false; row_count],
            header_row_count: 0,
        }
    }

    /// Construct a fully populated uniform text grid (`rows × cols`).
    pub fn uniform_text_grid(
        id: TableNodeId,
        rows: usize,
        cols: usize,
        font_size_px: f64,
        mut cell_text: impl FnMut(usize, usize) -> String,
    ) -> Self {
        let mut node = Self::new(id, rows, cols);
        let mut idx = 0usize;
        for r in 0..rows {
            for c in 0..cols {
                let txt = cell_text(r, c);
                node.cells
                    .push(NestedCellSpec::simple_text(idx, r, c, &txt, font_size_px));
                idx += 1;
            }
        }
        if rows > 0 {
            node.header_row_count = 1;
        }
        node
    }

    /// Mark physical row `row` as `cant_split`.
    pub fn set_row_cant_split(&mut self, row: usize, cant_split: bool) {
        if row >= self.cant_split_rows.len() {
            self.cant_split_rows.resize(row + 1, false);
        }
        self.cant_split_rows[row] = cant_split;
    }

    /// Check if physical row `row` is marked `cant_split` (either at row level or via any cell on that row).
    pub fn is_row_cant_split(&self, row: usize) -> bool {
        if self.cant_split_rows.get(row).copied().unwrap_or(false) {
            return true;
        }
        self.cells
            .iter()
            .any(|c| c.cant_split && c.origin_row == row && c.row_span <= 1)
    }

    /// Return a mutable reference to the cell originating at `(row, col)`.
    pub fn cell_mut(&mut self, row: usize, col: usize) -> Option<&mut NestedCellSpec> {
        self.cells
            .iter_mut()
            .find(|c| c.origin_row == row && c.origin_col == col)
    }

    /// Compute the observed nesting depth of this tree (capped safely to prevent infinite recursion).
    pub fn observed_nesting_depth(&self) -> usize {
        fn walk(node: &NestedTableNode, depth: usize, cap: usize) -> usize {
            if depth >= cap {
                return depth;
            }
            let mut max_d = depth;
            for cell in &node.cells {
                for child in &cell.nested_tables {
                    let cd = walk(child, depth + 1, cap);
                    if cd > max_d {
                        max_d = cd;
                    }
                }
            }
            max_d
        }
        walk(self, 0, MAX_ADV_NESTED_DEPTH + 4)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Solved Output Types
// ─────────────────────────────────────────────────────────────────────────────

/// Intrinsic min/max width and height bounds resolved bottom-up for a table subtree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntrinsicSizeBounds {
    pub min_width: f64,
    pub max_width: f64,
    pub min_height: f64,
    pub preferred_height: f64,
    pub col_min_widths: Vec<f64>,
    pub col_max_widths: Vec<f64>,
    pub max_depth_reached: usize,
    pub truncated_children: Vec<TableNodeId>,
    pub cycles_broken: Vec<TableNodeId>,
}

/// Placement of a solved nested child table inside its parent cell's coordinate space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedNestedTablePlacement {
    pub parent_cell_index: usize,
    pub nested_ordinal: usize,
    /// Bounding box relative to the owning parent table's top-left origin.
    pub local_rect: RectPx,
    pub table: SolvedNestedTable,
}

/// Fully laid-out cell inside a [`SolvedNestedTable`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedNestedCell {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub rect: RectPx,
    pub content_rect: RectPx,
    pub padding: CellPadding,
    pub intrinsic_min_width: f64,
    pub intrinsic_max_width: f64,
    pub text_height: f64,
    pub nested_height: f64,
    pub resolved_content_height: f64,
    pub line_heights: Vec<f64>,
    pub valign_offset: f64,
    pub nested_placements: Vec<SolvedNestedTablePlacement>,
    pub is_header: bool,
    pub cant_split: bool,
    pub numeric_value: Option<f64>,
}

/// Flattened absolute-coordinate view of a nested table for downstream painting/slicing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlattenedNestedTable {
    pub id: TableNodeId,
    pub depth: usize,
    pub parent_cell_index: usize,
    pub absolute_rect: RectPx,
    pub col_count: usize,
    pub row_count: usize,
}

/// Complete laid-out table tree produced by [`NestedTableSolver::solve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedNestedTable {
    pub id: TableNodeId,
    pub depth: usize,
    pub col_count: usize,
    pub row_count: usize,
    pub cell_spacing: f64,
    pub col_widths: Vec<f64>,
    pub col_xs: Vec<f64>,
    pub row_heights: Vec<f64>,
    pub row_ys: Vec<f64>,
    pub total_width: f64,
    pub total_height: f64,
    /// Positive horizontal overflow in pixels if even hard column floors exceeded the budget.
    pub overflow_width: f64,
    pub intrinsic: IntrinsicSizeBounds,
    pub cells: Vec<SolvedNestedCell>,
    pub truncated_children: Vec<TableNodeId>,
    pub cycles_broken: Vec<TableNodeId>,
    pub max_depth_reached: usize,
}

impl SolvedNestedTable {
    /// Look up the cell originating at `(row, col)`.
    pub fn cell_at(&self, row: usize, col: usize) -> Option<&SolvedNestedCell> {
        self.cells
            .iter()
            .find(|c| c.origin_row == row && c.origin_col == col)
    }

    /// Count all descendant nested tables recursively inside this solved tree.
    pub fn total_nested_table_count(&self) -> usize {
        let mut count = 0usize;
        for cell in &self.cells {
            for placement in &cell.nested_placements {
                count = count
                    .saturating_add(1)
                    .saturating_add(placement.table.total_nested_table_count());
            }
        }
        count
    }

    /// Collect flattened absolute rectangles for every nested descendant table relative to `(origin_x, origin_y)`.
    pub fn flatten_nested_placements(
        &self,
        origin_x: f64,
        origin_y: f64,
    ) -> Vec<FlattenedNestedTable> {
        let mut out = Vec::new();
        self.collect_flattened(origin_x, origin_y, &mut out);
        out
    }

    fn collect_flattened(&self, ox: f64, oy: f64, out: &mut Vec<FlattenedNestedTable>) {
        for cell in &self.cells {
            for placement in &cell.nested_placements {
                let abs = RectPx {
                    x: ox + placement.local_rect.x,
                    y: oy + placement.local_rect.y,
                    width: placement.local_rect.width,
                    height: placement.local_rect.height,
                };
                out.push(FlattenedNestedTable {
                    id: placement.table.id,
                    depth: placement.table.depth,
                    parent_cell_index: placement.parent_cell_index,
                    absolute_rect: abs,
                    col_count: placement.table.col_count,
                    row_count: placement.table.row_count,
                });
                placement.table.collect_flattened(abs.x, abs.y, out);
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Core Recursive Nested Table Solver
// ─────────────────────────────────────────────────────────────────────────────

/// Recursive intrinsic and constrained layout solver for arbitrarily nested tables.
#[derive(Debug, Clone)]
pub struct NestedTableSolver {
    config: NestedSolverConfig,
}

impl Default for NestedTableSolver {
    fn default() -> Self {
        Self::new(NestedSolverConfig::default())
    }
}

impl NestedTableSolver {
    pub const fn new(config: NestedSolverConfig) -> Self {
        Self { config }
    }

    pub const fn config(&self) -> &NestedSolverConfig {
        &self.config
    }

    /// Pass 1 (bottom-up): recursively compute min/max intrinsic widths and heights for `node`.
    pub fn measure_intrinsic(
        &self,
        node: &NestedTableNode,
        cache: &mut NestedConstraintCache,
    ) -> Result<IntrinsicSizeBounds, NestedSolverError> {
        let mut ancestors = Vec::with_capacity(MAX_ADV_NESTED_DEPTH + 2);
        self.measure_intrinsic_inner(node, 0, &mut ancestors, cache)
    }

    /// Full two-pass solve: bottom-up intrinsic sizing followed by top-down width distribution
    /// and bottom-up row height propagation under `container_width`.
    pub fn solve(
        &self,
        node: &NestedTableNode,
        container_width: f64,
        cache: &mut NestedConstraintCache,
    ) -> Result<SolvedNestedTable, NestedSolverError> {
        let mut ancestors = Vec::with_capacity(MAX_ADV_NESTED_DEPTH + 2);
        self.solve_inner(node, container_width.max(1.0), 0, &mut ancestors, cache)
    }

    fn measure_intrinsic_inner(
        &self,
        node: &NestedTableNode,
        depth: usize,
        ancestors: &mut Vec<TableNodeId>,
        cache: &mut NestedConstraintCache,
    ) -> Result<IntrinsicSizeBounds, NestedSolverError> {
        let max_depth = self.config.effective_max_depth();

        if ancestors.contains(&node.id) {
            return match self.config.depth_policy {
                DepthGuardPolicy::ReturnError => {
                    let mut chain = ancestors.clone();
                    chain.push(node.id);
                    Err(NestedSolverError::CycleDetected {
                        node_id: node.id,
                        ancestor_chain: chain,
                    })
                }
                DepthGuardPolicy::Truncate => Ok(IntrinsicSizeBounds {
                    min_width: 0.0,
                    max_width: 0.0,
                    min_height: 0.0,
                    preferred_height: 0.0,
                    col_min_widths: Vec::new(),
                    col_max_widths: Vec::new(),
                    max_depth_reached: depth,
                    truncated_children: Vec::new(),
                    cycles_broken: vec![node.id],
                }),
            };
        }

        if depth > max_depth {
            return match self.config.depth_policy {
                DepthGuardPolicy::ReturnError => Err(NestedSolverError::MaxDepthExceeded {
                    node_id: node.id,
                    depth,
                    max_depth,
                }),
                DepthGuardPolicy::Truncate => Ok(IntrinsicSizeBounds {
                    min_width: 0.0,
                    max_width: 0.0,
                    min_height: 0.0,
                    preferred_height: 0.0,
                    col_min_widths: Vec::new(),
                    col_max_widths: Vec::new(),
                    max_depth_reached: max_depth,
                    truncated_children: vec![node.id],
                    cycles_broken: Vec::new(),
                }),
            };
        }

        let cache_key = IntrinsicCacheKey {
            node_id: node.id,
            depth: depth as u8,
            max_depth: max_depth as u8,
        };
        if self.config.enable_cache
            && let Some(cached) = cache.get_intrinsic(cache_key)
        {
            return Ok(cached.clone());
        }

        if node.col_count == 0 {
            return Err(NestedSolverError::InvalidGrid {
                node_id: node.id,
                reason: "col_count must be >= 1".to_string(),
            });
        }

        ancestors.push(node.id);
        let result = self.compute_intrinsic_uncached(node, depth, ancestors, cache);
        ancestors.pop();

        let bounds = result?;
        if self.config.enable_cache && bounds.cycles_broken.is_empty() {
            cache.insert_intrinsic(cache_key, bounds.clone());
        }
        Ok(bounds)
    }

    fn compute_intrinsic_uncached(
        &self,
        node: &NestedTableNode,
        depth: usize,
        ancestors: &mut Vec<TableNodeId>,
        cache: &mut NestedConstraintCache,
    ) -> Result<IntrinsicSizeBounds, NestedSolverError> {
        let ncols = node.col_count;
        let nrows = node.row_count;
        let cs = node.cell_spacing.max(0.0);
        let floor = self.config.min_col_width.max(1.0);

        let mut col_min = vec![floor; ncols];
        let mut col_max = vec![floor; ncols];
        let mut max_depth_reached = depth;
        let mut truncated_children = Vec::new();
        let mut cycles_broken = Vec::new();

        // Seed explicit column widths if provided.
        for c in 0..ncols {
            if let Some(Some(ew)) = node.col_explicit_widths.get(c)
                && *ew > SOLVER_EPS
            {
                let clamped = ew.max(floor);
                col_min[c] = col_min[c].max(clamped);
                col_max[c] = col_max[c].max(clamped);
            }
        }

        // Measure every cell's intrinsic width & height bounds (recursing into nested children).
        let mut cell_demands: Vec<(usize, usize, f64, f64, f64, f64)> =
            Vec::with_capacity(node.cells.len());

        for cell in &node.cells {
            let mut inner_min_w = 0.0_f64;
            let mut inner_max_w = 0.0_f64;
            let mut inner_min_h = 0.0_f64;
            let mut inner_pref_h = 0.0_f64;
            let mut block_count = 0usize;

            for tb in &cell.text_blocks {
                inner_min_w = inner_min_w.max(tb.min_width);
                inner_max_w = inner_max_w.max(tb.max_width);
                let pref_h = tb.height_for_width(tb.max_width.max(1.0));
                let narrow_h = tb.height_for_width(tb.min_width.max(1.0));
                if block_count > 0 && (pref_h > SOLVER_EPS || narrow_h > SOLVER_EPS) {
                    inner_min_h += self.config.nested_block_gap;
                    inner_pref_h += self.config.nested_block_gap;
                }
                inner_min_h += pref_h;
                inner_pref_h += narrow_h.max(pref_h);
                if pref_h > SOLVER_EPS || narrow_h > SOLVER_EPS {
                    block_count += 1;
                }
            }

            for child in &cell.nested_tables {
                let child_bounds =
                    self.measure_intrinsic_inner(child, depth + 1, ancestors, cache)?;
                max_depth_reached = max_depth_reached.max(child_bounds.max_depth_reached);
                truncated_children.extend(child_bounds.truncated_children.iter().copied());
                cycles_broken.extend(child_bounds.cycles_broken.iter().copied());

                let child_min_outer = child_bounds.min_width + child.outer_margin.horiz();
                let child_max_outer = child_bounds.max_width + child.outer_margin.horiz();
                let child_min_h = child_bounds.min_height + child.outer_margin.vert();
                let child_pref_h = child_bounds.preferred_height + child.outer_margin.vert();

                inner_min_w = inner_min_w.max(child_min_outer);
                inner_max_w = inner_max_w.max(child_max_outer);

                if block_count > 0 && child_min_h > SOLVER_EPS {
                    inner_min_h += self.config.nested_block_gap;
                    inner_pref_h += self.config.nested_block_gap;
                }
                inner_min_h += child_min_h;
                inner_pref_h += child_pref_h;
                if child_min_h > SOLVER_EPS || child_min_outer > SOLVER_EPS {
                    block_count += 1;
                }
            }

            // Transpose axes if cell is rotated 90° or 270°.
            let (eff_min_w, eff_max_w, eff_min_h, eff_pref_h) = if cell.is_rotated_quarter_turn() {
                (
                    inner_min_h.max(self.config.default_line_height),
                    inner_pref_h.max(inner_min_h),
                    inner_min_w,
                    inner_max_w,
                )
            } else {
                (inner_min_w, inner_max_w, inner_min_h, inner_pref_h)
            };

            let mut total_cell_min_w = eff_min_w + cell.padding.horiz();
            let mut total_cell_max_w = eff_max_w + cell.padding.horiz();
            if let Some(dw) = cell.declared_width
                && dw > SOLVER_EPS
            {
                total_cell_max_w = total_cell_max_w.max(dw);
                total_cell_min_w = total_cell_min_w.min(total_cell_max_w);
            }
            let total_cell_min_h = (eff_min_h + cell.padding.vert()).max(cell.declared_height);
            let total_cell_pref_h = (eff_pref_h + cell.padding.vert()).max(total_cell_min_h);

            cell_demands.push((
                cell.origin_col.min(ncols - 1),
                cell.col_span
                    .max(1)
                    .min(ncols.saturating_sub(cell.origin_col)),
                total_cell_min_w,
                total_cell_max_w,
                total_cell_min_h,
                total_cell_pref_h,
            ));
        }

        // Propagate single-column cells first, then multi-column spans in ascending span order.
        let mut span_indices: Vec<usize> = (0..cell_demands.len()).collect();
        span_indices.sort_by_key(|&i| cell_demands[i].1);

        for idx in span_indices {
            let (c0, span, c_min_w, c_max_w, _, _) = cell_demands[idx];
            if span == 0 || c0 >= ncols {
                continue;
            }
            let c1 = (c0 + span).min(ncols);
            let actual_span = c1 - c0;
            let internal_spacing = if actual_span > 1 {
                2.0 * cs * ((actual_span - 1) as f64)
            } else {
                0.0
            };

            if actual_span == 1 {
                col_min[c0] = col_min[c0].max(c_min_w);
                col_max[c0] = col_max[c0].max(c_max_w).max(col_min[c0]);
            } else {
                distribute_span_deficit(&mut col_min[c0..c1], c_min_w - internal_spacing);
                distribute_span_deficit(&mut col_max[c0..c1], c_max_w - internal_spacing);
                for c in c0..c1 {
                    if col_max[c] < col_min[c] {
                        col_max[c] = col_min[c];
                    }
                }
            }
        }

        // Estimate bottom-up intrinsic row heights at preferred/min widths.
        let mut row_min_h = vec![0.0_f64; nrows];
        let mut row_pref_h = vec![0.0_f64; nrows];
        for (cell, &(_, _, _, _, c_min_h, c_pref_h)) in node.cells.iter().zip(cell_demands.iter()) {
            let r0 = cell.origin_row;
            if r0 >= nrows {
                continue;
            }
            let span = cell.row_span.max(1).min(nrows - r0);
            let internal_v = if span > 1 {
                2.0 * cs * ((span - 1) as f64)
            } else {
                0.0
            };
            if span == 1 {
                row_min_h[r0] = row_min_h[r0].max(c_min_h);
                row_pref_h[r0] = row_pref_h[r0].max(c_pref_h);
            } else {
                distribute_row_deficit(
                    &mut row_min_h[r0..r0 + span],
                    c_min_h - internal_v,
                    self.config.row_height_mode,
                );
                distribute_row_deficit(
                    &mut row_pref_h[r0..r0 + span],
                    c_pref_h - internal_v,
                    self.config.row_height_mode,
                );
            }
        }

        let horiz_spacing = 2.0 * cs * (ncols as f64);
        let vert_spacing = 2.0 * cs * (nrows as f64);
        let min_width = col_min.iter().sum::<f64>() + horiz_spacing;
        let max_width = (col_max.iter().sum::<f64>() + horiz_spacing).max(min_width);
        let min_height = row_min_h.iter().sum::<f64>() + vert_spacing;
        let preferred_height = (row_pref_h.iter().sum::<f64>() + vert_spacing).max(min_height);

        Ok(IntrinsicSizeBounds {
            min_width,
            max_width,
            min_height,
            preferred_height,
            col_min_widths: col_min,
            col_max_widths: col_max,
            max_depth_reached,
            truncated_children,
            cycles_broken,
        })
    }

    fn solve_inner(
        &self,
        node: &NestedTableNode,
        container_width: f64,
        depth: usize,
        ancestors: &mut Vec<TableNodeId>,
        cache: &mut NestedConstraintCache,
    ) -> Result<SolvedNestedTable, NestedSolverError> {
        let max_depth = self.config.effective_max_depth();

        if ancestors.contains(&node.id) {
            return match self.config.depth_policy {
                DepthGuardPolicy::ReturnError => {
                    let mut chain = ancestors.clone();
                    chain.push(node.id);
                    Err(NestedSolverError::CycleDetected {
                        node_id: node.id,
                        ancestor_chain: chain,
                    })
                }
                DepthGuardPolicy::Truncate => Ok(SolvedNestedTable {
                    id: node.id,
                    depth,
                    col_count: node.col_count,
                    row_count: node.row_count,
                    cell_spacing: node.cell_spacing.max(0.0),
                    col_widths: Vec::new(),
                    col_xs: Vec::new(),
                    row_heights: Vec::new(),
                    row_ys: Vec::new(),
                    total_width: 0.0,
                    total_height: 0.0,
                    overflow_width: 0.0,
                    intrinsic: IntrinsicSizeBounds {
                        min_width: 0.0,
                        max_width: 0.0,
                        min_height: 0.0,
                        preferred_height: 0.0,
                        col_min_widths: Vec::new(),
                        col_max_widths: Vec::new(),
                        max_depth_reached: depth,
                        truncated_children: Vec::new(),
                        cycles_broken: vec![node.id],
                    },
                    cells: Vec::new(),
                    truncated_children: Vec::new(),
                    cycles_broken: vec![node.id],
                    max_depth_reached: depth,
                }),
            };
        }

        if depth > max_depth {
            return match self.config.depth_policy {
                DepthGuardPolicy::ReturnError => Err(NestedSolverError::MaxDepthExceeded {
                    node_id: node.id,
                    depth,
                    max_depth,
                }),
                DepthGuardPolicy::Truncate => Ok(SolvedNestedTable {
                    id: node.id,
                    depth: max_depth,
                    col_count: node.col_count,
                    row_count: node.row_count,
                    cell_spacing: node.cell_spacing.max(0.0),
                    col_widths: Vec::new(),
                    col_xs: Vec::new(),
                    row_heights: Vec::new(),
                    row_ys: Vec::new(),
                    total_width: 0.0,
                    total_height: 0.0,
                    overflow_width: 0.0,
                    intrinsic: IntrinsicSizeBounds {
                        min_width: 0.0,
                        max_width: 0.0,
                        min_height: 0.0,
                        preferred_height: 0.0,
                        col_min_widths: Vec::new(),
                        col_max_widths: Vec::new(),
                        max_depth_reached: max_depth,
                        truncated_children: vec![node.id],
                        cycles_broken: Vec::new(),
                    },
                    cells: Vec::new(),
                    truncated_children: vec![node.id],
                    cycles_broken: Vec::new(),
                    max_depth_reached: max_depth,
                }),
            };
        }

        let target_budget = match node.declared_width {
            Some(dw) if dw > SOLVER_EPS => dw.min(container_width),
            _ => container_width,
        };
        let cache_key = LayoutCacheKey {
            node_id: node.id,
            quantized_budget: quantize_width_px(target_budget),
            depth: depth as u8,
            max_depth: max_depth as u8,
            stretch_flag: u8::from(self.config.stretch_to_budget),
        };
        if self.config.enable_cache
            && let Some(cached) = cache.get_layout(cache_key)
        {
            return Ok(cached.clone());
        }

        let intrinsic = self.measure_intrinsic_inner(node, depth, ancestors, cache)?;

        ancestors.push(node.id);
        let solved_res =
            self.solve_uncached(node, target_budget, depth, intrinsic, ancestors, cache);
        ancestors.pop();

        let solved = solved_res?;
        if self.config.enable_cache && solved.cycles_broken.is_empty() {
            cache.insert_layout(cache_key, solved.clone());
        }
        Ok(solved)
    }

    fn solve_uncached(
        &self,
        node: &NestedTableNode,
        target_budget: f64,
        depth: usize,
        intrinsic: IntrinsicSizeBounds,
        ancestors: &mut Vec<TableNodeId>,
        cache: &mut NestedConstraintCache,
    ) -> Result<SolvedNestedTable, NestedSolverError> {
        let ncols = node.col_count;
        let nrows = node.row_count;
        let cs = node.cell_spacing.max(0.0);
        let floor = self.config.min_col_width.max(1.0);

        let (col_widths, overflow_width) = distribute_column_widths(
            &intrinsic.col_min_widths,
            &intrinsic.col_max_widths,
            target_budget,
            cs,
            floor,
            self.config.stretch_to_budget,
            node.declared_width,
        );
        let col_xs = compute_axis_positions(&col_widths, cs);
        let total_width = col_widths.iter().sum::<f64>() + 2.0 * cs * (ncols as f64);

        let mut truncated_children = intrinsic.truncated_children.clone();
        let mut cycles_broken = intrinsic.cycles_broken.clone();
        let mut max_depth_reached = intrinsic.max_depth_reached.max(depth);

        // Pre-pass: compute each cell's resolved inner width, lay out text blocks and
        // recursively solve child nested tables under their exact parent cell budget.
        struct PendingCellLayout {
            cell_index: usize,
            origin_row: usize,
            origin_col: usize,
            row_span: usize,
            col_span: usize,
            cell_x: f64,
            cell_w: f64,
            padding: CellPadding,
            intrinsic_min_width: f64,
            intrinsic_max_width: f64,
            text_height: f64,
            nested_height: f64,
            total_content_height: f64,
            required_cell_height: f64,
            line_heights: Vec<f64>,
            vertical_align: VerticalAlign,
            nested_tables: Vec<(usize, SolvedNestedTable, TableMarginsPx)>,
            is_header: bool,
            cant_split: bool,
            numeric_value: Option<f64>,
        }

        let mut pending: Vec<PendingCellLayout> = Vec::with_capacity(node.cells.len());

        for cell in &node.cells {
            let c0 = cell.origin_col.min(ncols.saturating_sub(1));
            let span_c = cell.col_span.max(1).min(ncols.saturating_sub(c0));
            let r0 = cell.origin_row.min(nrows.saturating_sub(1));
            let span_r = if nrows == 0 {
                1
            } else {
                cell.row_span.max(1).min(nrows.saturating_sub(r0))
            };

            let cell_x = col_xs.get(c0).copied().unwrap_or(cs);
            let cell_w = spanned_extent(&col_widths, c0, span_c, cs);
            let inner_w = (cell_w - cell.padding.horiz()).max(1.0);

            let mut line_heights = Vec::new();
            let mut text_height = 0.0_f64;
            let mut nested_height = 0.0_f64;
            let mut total_content_height = 0.0_f64;
            let mut block_count = 0usize;
            let mut c_min_w = 0.0_f64;
            let mut c_max_w = 0.0_f64;

            for tb in &cell.text_blocks {
                c_min_w = c_min_w.max(tb.min_width);
                c_max_w = c_max_w.max(tb.max_width);
                let lines = tb.line_heights_for_width(inner_w);
                let bh: f64 = lines.iter().sum();
                if bh > SOLVER_EPS {
                    if block_count > 0 {
                        total_content_height += self.config.nested_block_gap;
                        text_height += self.config.nested_block_gap;
                    }
                    text_height += bh;
                    total_content_height += bh;
                    line_heights.extend(lines);
                    block_count += 1;
                }
            }

            let mut solved_children = Vec::with_capacity(cell.nested_tables.len());
            for (ordinal, child) in cell.nested_tables.iter().enumerate() {
                let child_budget = (inner_w - child.outer_margin.horiz()).max(1.0);
                let child_solved =
                    self.solve_inner(child, child_budget, depth + 1, ancestors, cache)?;
                max_depth_reached = max_depth_reached.max(child_solved.max_depth_reached);
                for tid in &child_solved.truncated_children {
                    if !truncated_children.contains(tid) {
                        truncated_children.push(*tid);
                    }
                }
                for cid in &child_solved.cycles_broken {
                    if !cycles_broken.contains(cid) {
                        cycles_broken.push(*cid);
                    }
                }
                c_min_w =
                    c_min_w.max(child_solved.intrinsic.min_width + child.outer_margin.horiz());
                c_max_w =
                    c_max_w.max(child_solved.intrinsic.max_width + child.outer_margin.horiz());

                let child_total_h = child_solved.total_height + child.outer_margin.vert();
                if child_total_h > SOLVER_EPS {
                    if block_count > 0 {
                        total_content_height += self.config.nested_block_gap;
                    }
                    nested_height += child_total_h;
                    total_content_height += child_total_h;
                    block_count += 1;
                }
                solved_children.push((ordinal, child_solved, child.outer_margin));
            }

            // Account for 90°/270° rotated cells where width/height roles transpose.
            let effective_content_h = if cell.is_rotated_quarter_turn() {
                c_max_w.max(total_content_height)
            } else {
                total_content_height
            };
            let required_cell_height =
                (effective_content_h + cell.padding.vert()).max(cell.declared_height);

            pending.push(PendingCellLayout {
                cell_index: cell.cell_index,
                origin_row: r0,
                origin_col: c0,
                row_span: span_r,
                col_span: span_c,
                cell_x,
                cell_w,
                padding: cell.padding,
                intrinsic_min_width: c_min_w + cell.padding.horiz(),
                intrinsic_max_width: c_max_w + cell.padding.horiz(),
                text_height,
                nested_height,
                total_content_height: effective_content_h,
                required_cell_height,
                line_heights,
                vertical_align: cell.vertical_align,
                nested_tables: solved_children,
                is_header: cell.is_header,
                cant_split: cell.cant_split,
                numeric_value: cell.numeric_value,
            });
        }

        // Bottom-up row height propagation: single-row cells first, then multi-row spans.
        let span_inputs: Vec<(usize, usize, f64)> = pending
            .iter()
            .map(|p| (p.origin_row, p.row_span, p.required_cell_height))
            .collect();
        let row_heights =
            solve_bottom_up_row_heights(nrows, &span_inputs, cs, self.config.row_height_mode);
        let row_ys = compute_axis_positions(&row_heights, cs);
        let total_height = row_heights.iter().sum::<f64>() + 2.0 * cs * (nrows as f64);

        // Finalize cell rectangles, vertical alignment offsets, and nested table placement rects.
        let mut solved_cells = Vec::with_capacity(pending.len());
        for p in pending {
            let cell_y = row_ys.get(p.origin_row).copied().unwrap_or(cs);
            let cell_h = spanned_extent(&row_heights, p.origin_row, p.row_span, cs);
            let rect = RectPx {
                x: p.cell_x,
                y: cell_y,
                width: p.cell_w,
                height: cell_h,
            };
            let content_rect = RectPx {
                x: rect.x + p.padding.left,
                y: rect.y + p.padding.top,
                width: (rect.width - p.padding.horiz()).max(0.0),
                height: (rect.height - p.padding.vert()).max(0.0),
            };
            let slack = (content_rect.height - p.total_content_height).max(0.0);
            let valign_offset = match p.vertical_align {
                VerticalAlign::Top => 0.0,
                VerticalAlign::Center => slack * 0.5,
                VerticalAlign::Bottom => slack,
            };

            let mut cursor_y = content_rect.y + valign_offset + p.text_height;
            if p.text_height > SOLVER_EPS && !p.nested_tables.is_empty() {
                cursor_y += self.config.nested_block_gap;
            }
            let mut nested_placements = Vec::with_capacity(p.nested_tables.len());
            for (idx, (ordinal, child_table, child_margin)) in
                p.nested_tables.into_iter().enumerate()
            {
                if idx > 0 {
                    cursor_y += self.config.nested_block_gap;
                }
                let local_rect = RectPx {
                    x: content_rect.x + child_margin.left,
                    y: cursor_y + child_margin.top,
                    width: child_table.total_width,
                    height: child_table.total_height,
                };
                cursor_y += child_table.total_height + child_margin.vert();
                nested_placements.push(SolvedNestedTablePlacement {
                    parent_cell_index: p.cell_index,
                    nested_ordinal: ordinal,
                    local_rect,
                    table: child_table,
                });
            }

            solved_cells.push(SolvedNestedCell {
                cell_index: p.cell_index,
                origin_row: p.origin_row,
                origin_col: p.origin_col,
                row_span: p.row_span,
                col_span: p.col_span,
                rect,
                content_rect,
                padding: p.padding,
                intrinsic_min_width: p.intrinsic_min_width,
                intrinsic_max_width: p.intrinsic_max_width,
                text_height: p.text_height,
                nested_height: p.nested_height,
                resolved_content_height: p.total_content_height,
                line_heights: p.line_heights,
                valign_offset,
                nested_placements,
                is_header: p.is_header,
                cant_split: p.cant_split,
                numeric_value: p.numeric_value,
            });
        }

        Ok(SolvedNestedTable {
            id: node.id,
            depth,
            col_count: ncols,
            row_count: nrows,
            cell_spacing: cs,
            col_widths,
            col_xs,
            row_heights,
            row_ys,
            total_width,
            total_height,
            overflow_width,
            intrinsic,
            cells: solved_cells,
            truncated_children,
            cycles_broken,
            max_depth_reached,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Pure Distribution & Axis Geometry Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Distribute a width budget proportionally across columns given `(col_min, col_max)`.
///
/// Returns `(resolved_col_widths, horizontal_overflow_px)`.
/// - When `avail >= sum(max)`: allocates `col_max`, optionally stretching proportionally up to
///   `declared_width` or `avail`.
/// - When `sum(min) <= avail < sum(max)`: allocates `min + (avail - sum_min) * (max - min) / (sum_max - sum_min)`.
/// - When `avail < sum(min)`: compresses excess above `min_floor` proportionally while respecting
///   the hard floor, returning any unavoidable overflow in the second tuple element.
pub fn distribute_column_widths(
    col_min: &[f64],
    col_max: &[f64],
    budget_width: f64,
    cell_spacing: f64,
    min_floor: f64,
    stretch_to_budget: bool,
    declared_width: Option<f64>,
) -> (Vec<f64>, f64) {
    let ncols = col_min.len();
    if ncols == 0 {
        return (Vec::new(), 0.0);
    }

    let cs = cell_spacing.max(0.0);
    let floor = min_floor.max(1.0);
    let spacing_overhead = 2.0 * cs * (ncols as f64);
    let avail = (budget_width - spacing_overhead).max(0.0);

    let mins: Vec<f64> = col_min.iter().map(|&w| w.max(floor)).collect();
    let maxs: Vec<f64> = col_min
        .iter()
        .zip(col_max.iter())
        .map(|(&mn, &mx)| mx.max(mn).max(floor))
        .collect();

    let sum_min: f64 = mins.iter().sum();
    let sum_max: f64 = maxs.iter().sum();
    let sum_floor = floor * (ncols as f64);

    if avail >= sum_max - SOLVER_EPS {
        let mut widths = maxs;
        let desired_inner = match declared_width {
            Some(dw) if dw > SOLVER_EPS => (dw.min(budget_width) - spacing_overhead).max(sum_max),
            _ if stretch_to_budget => avail,
            _ => sum_max,
        };
        if desired_inner > sum_max + SOLVER_EPS {
            let extra = desired_inner - sum_max;
            if sum_max > SOLVER_EPS {
                for w in &mut widths {
                    *w += extra * (*w / sum_max);
                }
            } else {
                let share = extra / (ncols as f64);
                for w in &mut widths {
                    *w += share;
                }
            }
        }
        return (widths, 0.0);
    }

    if avail >= sum_min - SOLVER_EPS {
        let slack_avail = (avail - sum_min).max(0.0);
        let slack_total = (sum_max - sum_min).max(0.0);
        let mut widths = Vec::with_capacity(ncols);
        for c in 0..ncols {
            let w = if slack_total > SOLVER_EPS {
                mins[c] + slack_avail * ((maxs[c] - mins[c]) / slack_total)
            } else {
                mins[c]
            };
            widths.push(w);
        }
        return (widths, 0.0);
    }

    // Tight budget (< sum_min): compress columns proportionally above `floor`.
    if avail <= sum_floor + SOLVER_EPS {
        let widths = vec![floor; ncols];
        let overflow = (sum_floor + spacing_overhead - budget_width).max(0.0);
        return (widths, overflow);
    }

    let compressible_budget = (avail - sum_floor).max(0.0);
    let compressible_total: f64 = mins.iter().map(|&m| (m - floor).max(0.0)).sum();
    let mut widths = Vec::with_capacity(ncols);
    for &m in &mins {
        let excess = (m - floor).max(0.0);
        let w = if compressible_total > SOLVER_EPS {
            floor + compressible_budget * (excess / compressible_total)
        } else {
            avail / (ncols as f64)
        };
        widths.push(w.max(floor));
    }
    let total_used = widths.iter().sum::<f64>() + spacing_overhead;
    let overflow = (total_used - budget_width).max(0.0);
    (widths, overflow)
}

/// Bottom-up row height solver resolving single-row demands before multi-row spans.
pub fn solve_bottom_up_row_heights(
    row_count: usize,
    cell_spans: &[(usize, usize, f64)],
    cell_spacing: f64,
    mode: RowHeightDistMode,
) -> Vec<f64> {
    if row_count == 0 {
        return Vec::new();
    }
    let cs = cell_spacing.max(0.0);
    let mut heights = vec![0.0_f64; row_count];

    // Pass 1: single-row cells (`row_span == 1`).
    for &(r0, span, req_h) in cell_spans {
        if r0 < row_count && span <= 1 {
            heights[r0] = heights[r0].max(req_h.max(0.0));
        }
    }

    // Pass 2: multi-row spans ordered ascending by span length so tight spans tighten first.
    let mut multi: Vec<(usize, usize, f64)> = cell_spans
        .iter()
        .copied()
        .filter(|&(r0, span, _)| r0 < row_count && span > 1)
        .collect();
    multi.sort_by_key(|&(_, span, _)| span);

    for (r0, span, req_h) in multi {
        let r1 = (r0 + span).min(row_count);
        let actual_span = r1.saturating_sub(r0);
        if actual_span == 0 {
            continue;
        }
        let internal_v = if actual_span > 1 {
            2.0 * cs * ((actual_span - 1) as f64)
        } else {
            0.0
        };
        distribute_row_deficit(&mut heights[r0..r1], req_h - internal_v, mode);
    }

    heights
}

fn distribute_span_deficit(slice: &mut [f64], target_sum: f64) {
    if slice.is_empty() || target_sum <= SOLVER_EPS {
        return;
    }
    let current: f64 = slice.iter().sum();
    if target_sum <= current + SOLVER_EPS {
        return;
    }
    let deficit = target_sum - current;
    if current > SOLVER_EPS {
        for v in slice.iter_mut() {
            *v += deficit * (*v / current);
        }
    } else {
        let share = deficit / (slice.len() as f64);
        for v in slice.iter_mut() {
            *v += share;
        }
    }
}

fn distribute_row_deficit(slice: &mut [f64], target_sum: f64, mode: RowHeightDistMode) {
    if slice.is_empty() || target_sum <= SOLVER_EPS {
        return;
    }
    let current: f64 = slice.iter().sum();
    if target_sum <= current + SOLVER_EPS {
        return;
    }
    let deficit = target_sum - current;
    match mode {
        RowHeightDistMode::LastSpannedRow => {
            if let Some(last) = slice.last_mut() {
                *last += deficit;
            }
        }
        RowHeightDistMode::Equal => {
            let share = deficit / (slice.len() as f64);
            for v in slice.iter_mut() {
                *v += share;
            }
        }
        RowHeightDistMode::Proportional => {
            distribute_span_deficit(slice, target_sum);
        }
    }
}

/// Compute 1D axis offsets (`col_xs` or `row_ys`) honoring outer and inter-cell `cell_spacing`.
pub fn compute_axis_positions(sizes: &[f64], cell_spacing: f64) -> Vec<f64> {
    let cs = cell_spacing.max(0.0);
    let mut offsets = Vec::with_capacity(sizes.len());
    let mut cursor = cs;
    for &sz in sizes {
        offsets.push(cursor);
        cursor += sz.max(0.0) + 2.0 * cs;
    }
    offsets
}

/// Compute the total extent of `span` contiguous columns or rows including internal spacing.
pub fn spanned_extent(sizes: &[f64], start: usize, span: usize, cell_spacing: f64) -> f64 {
    if span == 0 || start >= sizes.len() {
        return 0.0;
    }
    let end = (start + span).min(sizes.len());
    let actual = end - start;
    let sum: f64 = sizes[start..end].iter().sum();
    let cs = cell_spacing.max(0.0);
    sum + (actual.saturating_sub(1) as f64) * 2.0 * cs
}
