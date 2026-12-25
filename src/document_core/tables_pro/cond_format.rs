//! Conditional Formatting Engine (`tables_pro::cond_format`).
//!
//! Evaluates spreadsheet-style conditional formatting rules over an HWP [`Table`]
//! and applies cell style mutations (`BorderFill` background colors and `CharShape`
//! font styling) cleanly into [`DocInfo`]:
//! - **2-Color & 3-Color Gradient Color Scales** (per-cell `ColorRef` interpolation)
//! - **In-Cell Data Bars** (proportional width fill metadata with positive/negative axis)
//! - **Icon Sets** (`TrafficLights`, `Arrows`, `Stars`)
//! - **Highlight Rules** (`GreaterThan`, `LessThan`, `Between`, `Equals`, `ContainsText`,
//!   `DuplicateValues`, `UniqueValues`, `TopN`, `BottomN`, `AboveAverage`, `BelowAverage`)

use crate::document_core::tables_pro::{
    detect_header_rows, ensure_border_fill_with_bg, ensure_char_shape_override, parse_number,
    resolve_cell_anchor, set_cell_text,
};
use crate::error::{Hwp2xError, Result};
use crate::model::{DocInfo, Table};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Inclusive rectangular cell range inside a [`Table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CellRange {
    pub start_row: usize,
    pub end_row: usize,
    pub start_col: usize,
    pub end_col: usize,
}

impl CellRange {
    /// Construct an inclusive range, automatically normalizing swapped endpoints.
    pub const fn new(r0: usize, c0: usize, r1: usize, c1: usize) -> Self {
        let (start_row, end_row) = if r0 <= r1 { (r0, r1) } else { (r1, r0) };
        let (start_col, end_col) = if c0 <= c1 { (c0, c1) } else { (c1, c0) };
        Self {
            start_row,
            end_row,
            start_col,
            end_col,
        }
    }

    /// Single-column inclusive range `[start_row..=end_row]` at `col`.
    pub const fn column(col: usize, start_row: usize, end_row: usize) -> Self {
        Self::new(start_row, col, end_row, col)
    }

    /// Body rows of a single column (skipping detected leading header rows).
    pub fn body_column(table: &Table, col: usize) -> Option<Self> {
        let header_rows = detect_header_rows(table, None);
        if table.rows.len() <= header_rows || col >= usize::from(table.col_count) {
            return None;
        }
        Some(Self::column(col, header_rows, table.rows.len() - 1))
    }

    /// All body cells of `table` (skipping detected leading header rows).
    pub fn all_body(table: &Table) -> Option<Self> {
        let header_rows = detect_header_rows(table, None);
        if table.rows.len() <= header_rows || table.col_count == 0 {
            return None;
        }
        Some(Self::new(
            header_rows,
            0,
            table.rows.len() - 1,
            usize::from(table.col_count) - 1,
        ))
    }
}

/// 2-color linear gradient scale specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorScale2 {
    pub min_color: ColorRef,
    pub max_color: ColorRef,
    pub min_value: Option<f64>,
    pub max_value: Option<f64>,
}

impl ColorScale2 {
    pub const fn new(min_color: ColorRef, max_color: ColorRef) -> Self {
        Self {
            min_color,
            max_color,
            min_value: None,
            max_value: None,
        }
    }
}

/// 3-color linear gradient scale specification (low → mid → high).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorScale3 {
    pub min_color: ColorRef,
    pub mid_color: ColorRef,
    pub max_color: ColorRef,
    pub min_value: Option<f64>,
    pub mid_value: Option<f64>,
    pub max_value: Option<f64>,
}

impl ColorScale3 {
    pub const fn new(min_color: ColorRef, mid_color: ColorRef, max_color: ColorRef) -> Self {
        Self {
            min_color,
            mid_color,
            max_color,
            min_value: None,
            mid_value: None,
            max_value: None,
        }
    }

    /// Classic red → yellow → green heatmap scale.
    pub const fn red_yellow_green() -> Self {
        Self::new(
            ColorRef::rgb(248, 105, 107),
            ColorRef::rgb(255, 235, 132),
            ColorRef::rgb(99, 190, 123),
        )
    }
}

/// Linearly interpolate between two sRGB [`ColorRef`] values (`t` clamped to `[0.0, 1.0]`).
pub fn interpolate_color_2(min_color: ColorRef, max_color: ColorRef, t: f64) -> ColorRef {
    let t = t.clamp(0.0, 1.0);
    let lerp = |a: u8, b: u8| -> u8 {
        (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    ColorRef::rgb(
        lerp(min_color.r, max_color.r),
        lerp(min_color.g, max_color.g),
        lerp(min_color.b, max_color.b),
    )
}

/// Interpolate a 3-color gradient (`min_color` at `min_val`, `mid_color` at `mid_val`, `max_color` at `max_val`).
pub fn interpolate_color_3(
    value: f64,
    min_val: f64,
    mid_val: f64,
    max_val: f64,
    min_color: ColorRef,
    mid_color: ColorRef,
    max_color: ColorRef,
) -> ColorRef {
    if (max_val - min_val).abs() < f64::EPSILON {
        return mid_color;
    }
    if value <= min_val {
        return min_color;
    }
    if value >= max_val {
        return max_color;
    }
    if value <= mid_val {
        let span = mid_val - min_val;
        if span.abs() < f64::EPSILON {
            mid_color
        } else {
            interpolate_color_2(min_color, mid_color, (value - min_val) / span)
        }
    } else {
        let span = max_val - mid_val;
        if span.abs() < f64::EPSILON {
            max_color
        } else {
            interpolate_color_2(mid_color, max_color, (value - mid_val) / span)
        }
    }
}

/// Configuration for proportional in-cell data bars.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataBarRule {
    pub fill_color: ColorRef,
    pub negative_color: Option<ColorRef>,
    pub border_color: Option<ColorRef>,
    pub min_value: Option<f64>,
    pub max_value: Option<f64>,
    pub gradient: bool,
    pub show_value: bool,
}

impl DataBarRule {
    pub const fn new(fill_color: ColorRef) -> Self {
        Self {
            fill_color,
            negative_color: Some(ColorRef::rgb(230, 85, 85)),
            border_color: None,
            min_value: None,
            max_value: None,
            gradient: true,
            show_value: true,
        }
    }
}

/// Computed in-cell data bar fill metadata for layout/rendering engines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataBarFill {
    /// Bar fill width as a fraction of cell width in `[0.0, 1.0]`.
    pub ratio: f64,
    /// Normalized zero-axis offset from cell left edge in `[0.0, 1.0]`.
    pub axis_position: f64,
    /// True when the bar extends leftward from `axis_position` for a negative number.
    pub negative: bool,
    pub fill_color: ColorRef,
    pub border_color: Option<ColorRef>,
    pub gradient: bool,
    pub show_value: bool,
}

/// Built-in 3-tier conditional icon sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IconSetKind {
    TrafficLights,
    Arrows,
    Stars,
}

/// Resolved icon glyph emitted for a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IconGlyph {
    TrafficGreen,
    TrafficYellow,
    TrafficRed,
    ArrowUp,
    ArrowRight,
    ArrowDown,
    StarFull,
    StarHalf,
    StarEmpty,
}

impl IconGlyph {
    /// Unicode glyph representation suitable for text annotation or SVG/PDF rendering.
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::TrafficGreen => "🟢",
            Self::TrafficYellow => "🟡",
            Self::TrafficRed => "🔴",
            Self::ArrowUp => "⬆",
            Self::ArrowRight => "➡",
            Self::ArrowDown => "⬇",
            Self::StarFull => "★",
            Self::StarHalf => "⯪",
            Self::StarEmpty => "☆",
        }
    }

    /// Semantic accent color associated with this icon.
    pub const fn color(self) -> ColorRef {
        match self {
            Self::TrafficGreen | Self::ArrowUp => ColorRef::rgb(46, 160, 67),
            Self::TrafficYellow | Self::ArrowRight | Self::StarFull | Self::StarHalf => {
                ColorRef::rgb(217, 155, 22)
            }
            Self::TrafficRed | Self::ArrowDown => ColorRef::rgb(218, 54, 51),
            Self::StarEmpty => ColorRef::rgb(160, 168, 178),
        }
    }
}

/// Icon set rule configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IconSetRule {
    pub kind: IconSetKind,
    /// Reverse high/low mapping (e.g. lower cost = green).
    pub reverse: bool,
    /// Optional explicit numeric cutoffs `(low_to_mid, mid_to_high)`.
    /// When `None`, splits `[min, max]` into equal thirds (`1/3`, `2/3`).
    pub thresholds: Option<(f64, f64)>,
    /// When `true`, [`apply_conditional_formatting`] prepends `"{symbol} "` to cell text.
    pub annotate_cell_text: bool,
}

impl IconSetRule {
    pub const fn new(kind: IconSetKind) -> Self {
        Self {
            kind,
            reverse: false,
            thresholds: None,
            annotate_cell_text: false,
        }
    }
}

/// Highlight predicate for conditional formatting rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum HighlightCondition {
    GreaterThan(f64),
    LessThan(f64),
    /// Inclusive numeric range `[low, high]`.
    Between(f64, f64),
    Equals(String),
    ContainsText(String),
    /// Cells whose trimmed (case-insensitive) non-empty text appears 2 or more times in the range.
    DuplicateValues,
    /// Cells whose trimmed (case-insensitive) non-empty text appears exactly once in the range.
    UniqueValues,
    /// Top `N` largest numeric values in the range (inclusive of ties at the Nth value).
    TopN(usize),
    /// Bottom `N` smallest numeric values in the range (inclusive of ties at the Nth value).
    BottomN(usize),
    /// Strictly greater than the numeric mean of the range.
    AboveAverage,
    /// Strictly less than the numeric mean of the range.
    BelowAverage,
}

/// Visual style overrides applied when a [`HighlightRule`] matches a cell.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CellStyleOverride {
    pub background_color: Option<ColorRef>,
    pub text_color: Option<ColorRef>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
}

impl CellStyleOverride {
    /// Preset: soft red fill with dark red bold text (Excel-style alert).
    pub const fn light_red_fill() -> Self {
        Self {
            background_color: Some(ColorRef::rgb(255, 199, 206)),
            text_color: Some(ColorRef::rgb(156, 0, 6)),
            bold: Some(true),
            italic: None,
        }
    }

    /// Preset: soft green fill with dark green bold text.
    pub const fn light_green_fill() -> Self {
        Self {
            background_color: Some(ColorRef::rgb(198, 239, 206)),
            text_color: Some(ColorRef::rgb(0, 97, 0)),
            bold: Some(true),
            italic: None,
        }
    }

    /// Preset: soft yellow fill with dark amber text.
    pub const fn light_yellow_fill() -> Self {
        Self {
            background_color: Some(ColorRef::rgb(255, 235, 156)),
            text_color: Some(ColorRef::rgb(156, 101, 0)),
            bold: None,
            italic: None,
        }
    }
}

/// Highlight rule pairing a [`HighlightCondition`] with a [`CellStyleOverride`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HighlightRule {
    pub condition: HighlightCondition,
    pub style: CellStyleOverride,
}

/// Discriminated union of all supported conditional formatting rule kinds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConditionalFormatKind {
    ColorScale2(ColorScale2),
    ColorScale3(ColorScale3),
    DataBar(DataBarRule),
    IconSet(IconSetRule),
    Highlight(HighlightRule),
}

/// A conditional formatting rule targeting a [`CellRange`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionalFormatRule {
    pub range: CellRange,
    pub kind: ConditionalFormatKind,
    /// When `true`, subsequent rules in the slice will not modify a cell matched by this rule.
    pub stop_if_true: bool,
}

impl ConditionalFormatRule {
    pub fn new(range: CellRange, kind: ConditionalFormatKind) -> Self {
        Self {
            range,
            kind,
            stop_if_true: false,
        }
    }

    pub fn stop_if_true(mut self, stop: bool) -> Self {
        self.stop_if_true = stop;
        self
    }
}

/// Resolved conditional formatting state for a single table cell `(row, col)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellFormatEval {
    pub row: usize,
    pub col: usize,
    pub background_color: Option<ColorRef>,
    pub text_color: Option<ColorRef>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub data_bar: Option<DataBarFill>,
    pub icon: Option<IconGlyph>,
    pub annotate_icon_text: bool,
    pub matched_rule_indices: Vec<usize>,
}

impl CellFormatEval {
    fn new(row: usize, col: usize) -> Self {
        Self {
            row,
            col,
            background_color: None,
            text_color: None,
            bold: None,
            italic: None,
            data_bar: None,
            icon: None,
            annotate_icon_text: false,
            matched_rule_indices: Vec::new(),
        }
    }
}

/// Aggregate evaluation report mapping `(row, col)` to resolved [`CellFormatEval`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConditionalFormatReport {
    pub cells: BTreeMap<(usize, usize), CellFormatEval>,
    pub border_fills_created: usize,
    pub char_shapes_created: usize,
}

impl ConditionalFormatReport {
    pub fn get(&self, row: usize, col: usize) -> Option<&CellFormatEval> {
        self.cells.get(&(row, col))
    }
}

/// Snapshot of values collected from a [`CellRange`] inside a [`Table`].
struct RangeSnapshot {
    /// Unique anchor coordinates `(row, col)` inside the range, paired with raw text and optional parsed number.
    entries: Vec<(usize, usize, String, Option<f64>)>,
    numeric_min: Option<f64>,
    numeric_max: Option<f64>,
    numeric_mean: Option<f64>,
    /// Case-folded trimmed non-empty text frequencies across the range.
    text_counts: HashMap<String, usize>,
}

fn collect_range_snapshot(table: &Table, range: CellRange) -> Result<RangeSnapshot> {
    if table.rows.is_empty() || table.col_count == 0 {
        return Ok(RangeSnapshot {
            entries: Vec::new(),
            numeric_min: None,
            numeric_max: None,
            numeric_mean: None,
            text_counts: HashMap::new(),
        });
    }
    let max_r = table.rows.len() - 1;
    let max_c = usize::from(table.col_count) - 1;
    if range.start_row > max_r || range.start_col > max_c {
        return Err(Hwp2xError::InvalidIndex(format!(
            "Conditional formatting range ({}, {})..=({}, {}) starts outside table ({}x{})",
            range.start_row,
            range.start_col,
            range.end_row,
            range.end_col,
            table.rows.len(),
            table.col_count
        )));
    }
    let end_r = range.end_row.min(max_r);
    let end_c = range.end_col.min(max_c);

    let mut seen_anchors = BTreeMap::<(usize, usize), ()>::new();
    let mut entries = Vec::new();
    let mut numeric_vals = Vec::new();
    let mut text_counts: HashMap<String, usize> = HashMap::new();

    for r in range.start_row..=end_r {
        for c in range.start_col..=end_c {
            let Some((ar, ac)) = resolve_cell_anchor(table, r, c) else {
                continue;
            };
            if seen_anchors.insert((ar, ac), ()).is_some() {
                continue;
            }
            let text = table
                .cell(ar, ac)
                .map(crate::model::TableCell::plain_text)
                .unwrap_or_default();
            let trimmed = text.trim().to_string();
            if !trimmed.is_empty() {
                *text_counts.entry(trimmed.to_lowercase()).or_insert(0) += 1;
            }
            let num = parse_number(&trimmed);
            if let Some(v) = num {
                numeric_vals.push(v);
            }
            entries.push((ar, ac, trimmed, num));
        }
    }

    let numeric_min = numeric_vals.iter().copied().reduce(f64::min);
    let numeric_max = numeric_vals.iter().copied().reduce(f64::max);
    let numeric_mean = if numeric_vals.is_empty() {
        None
    } else {
        Some(numeric_vals.iter().sum::<f64>() / (numeric_vals.len() as f64))
    };

    Ok(RangeSnapshot {
        entries,
        numeric_min,
        numeric_max,
        numeric_mean,
        text_counts,
    })
}

fn pick_icon(kind: IconSetKind, tier: u8, reverse: bool) -> IconGlyph {
    let effective = if reverse { 2 - tier } else { tier };
    match (kind, effective) {
        (IconSetKind::TrafficLights, 2) => IconGlyph::TrafficGreen,
        (IconSetKind::TrafficLights, 1) => IconGlyph::TrafficYellow,
        (IconSetKind::TrafficLights, _) => IconGlyph::TrafficRed,
        (IconSetKind::Arrows, 2) => IconGlyph::ArrowUp,
        (IconSetKind::Arrows, 1) => IconGlyph::ArrowRight,
        (IconSetKind::Arrows, _) => IconGlyph::ArrowDown,
        (IconSetKind::Stars, 2) => IconGlyph::StarFull,
        (IconSetKind::Stars, 1) => IconGlyph::StarHalf,
        (IconSetKind::Stars, _) => IconGlyph::StarEmpty,
    }
}

/// Evaluate all conditional formatting rules over `table` without mutating it.
pub fn evaluate_conditional_formatting(
    table: &Table,
    rules: &[ConditionalFormatRule],
) -> Result<ConditionalFormatReport> {
    let mut cells: BTreeMap<(usize, usize), CellFormatEval> = BTreeMap::new();
    let mut stopped_cells: BTreeMap<(usize, usize), bool> = BTreeMap::new();

    for (rule_idx, rule) in rules.iter().enumerate() {
        let snap = collect_range_snapshot(table, rule.range)?;

        match &rule.kind {
            ConditionalFormatKind::ColorScale2(cs) => {
                let (Some(auto_min), Some(auto_max)) = (snap.numeric_min, snap.numeric_max) else {
                    continue;
                };
                let min_v = cs.min_value.unwrap_or(auto_min);
                let max_v = cs.max_value.unwrap_or(auto_max);
                let span = max_v - min_v;

                for &(r, c, _, num_opt) in &snap.entries {
                    if *stopped_cells.get(&(r, c)).unwrap_or(&false) {
                        continue;
                    }
                    let Some(v) = num_opt else { continue };
                    let t = if span.abs() < f64::EPSILON {
                        0.0
                    } else {
                        ((v - min_v) / span).clamp(0.0, 1.0)
                    };
                    let color = interpolate_color_2(cs.min_color, cs.max_color, t);
                    let eval = cells
                        .entry((r, c))
                        .or_insert_with(|| CellFormatEval::new(r, c));
                    eval.background_color = Some(color);
                    eval.matched_rule_indices.push(rule_idx);
                    if rule.stop_if_true {
                        stopped_cells.insert((r, c), true);
                    }
                }
            }
            ConditionalFormatKind::ColorScale3(cs) => {
                let (Some(auto_min), Some(auto_max)) = (snap.numeric_min, snap.numeric_max) else {
                    continue;
                };
                let min_v = cs.min_value.unwrap_or(auto_min);
                let max_v = cs.max_value.unwrap_or(auto_max);
                let mid_v = cs.mid_value.unwrap_or((min_v + max_v) * 0.5);

                for &(r, c, _, num_opt) in &snap.entries {
                    if *stopped_cells.get(&(r, c)).unwrap_or(&false) {
                        continue;
                    }
                    let Some(v) = num_opt else { continue };
                    let color = interpolate_color_3(
                        v,
                        min_v,
                        mid_v,
                        max_v,
                        cs.min_color,
                        cs.mid_color,
                        cs.max_color,
                    );
                    let eval = cells
                        .entry((r, c))
                        .or_insert_with(|| CellFormatEval::new(r, c));
                    eval.background_color = Some(color);
                    eval.matched_rule_indices.push(rule_idx);
                    if rule.stop_if_true {
                        stopped_cells.insert((r, c), true);
                    }
                }
            }
            ConditionalFormatKind::DataBar(db) => {
                let (Some(auto_min), Some(auto_max)) = (snap.numeric_min, snap.numeric_max) else {
                    continue;
                };
                let min_v = db.min_value.unwrap_or_else(|| auto_min.min(0.0));
                let max_v = db.max_value.unwrap_or_else(|| auto_max.max(0.0));
                let span = (max_v - min_v).abs();

                let axis_position = if min_v >= 0.0 {
                    0.0
                } else if max_v <= 0.0 {
                    1.0
                } else if span > f64::EPSILON {
                    (-min_v / span).clamp(0.0, 1.0)
                } else {
                    0.0
                };

                for &(r, c, _, num_opt) in &snap.entries {
                    if *stopped_cells.get(&(r, c)).unwrap_or(&false) {
                        continue;
                    }
                    let Some(v) = num_opt else { continue };
                    let clamped = v.clamp(min_v, max_v);
                    let negative = clamped < 0.0;
                    let ratio = if span < f64::EPSILON {
                        0.0
                    } else if min_v >= 0.0 {
                        ((clamped - min_v) / span).clamp(0.0, 1.0)
                    } else if max_v <= 0.0 {
                        ((max_v - clamped) / span).clamp(0.0, 1.0)
                    } else {
                        (clamped.abs() / span).clamp(0.0, 1.0)
                    };
                    let fill_color = if negative {
                        db.negative_color.unwrap_or(db.fill_color)
                    } else {
                        db.fill_color
                    };

                    let eval = cells
                        .entry((r, c))
                        .or_insert_with(|| CellFormatEval::new(r, c));
                    eval.data_bar = Some(DataBarFill {
                        ratio,
                        axis_position,
                        negative,
                        fill_color,
                        border_color: db.border_color,
                        gradient: db.gradient,
                        show_value: db.show_value,
                    });
                    eval.matched_rule_indices.push(rule_idx);
                    if rule.stop_if_true {
                        stopped_cells.insert((r, c), true);
                    }
                }
            }
            ConditionalFormatKind::IconSet(icon_rule) => {
                let (Some(min_v), Some(max_v)) = (snap.numeric_min, snap.numeric_max) else {
                    continue;
                };
                let (t_low, t_high) = icon_rule.thresholds.unwrap_or_else(|| {
                    let span = max_v - min_v;
                    (min_v + span / 3.0, min_v + (span * 2.0) / 3.0)
                });

                for &(r, c, _, num_opt) in &snap.entries {
                    if *stopped_cells.get(&(r, c)).unwrap_or(&false) {
                        continue;
                    }
                    let Some(v) = num_opt else { continue };
                    let tier =
                        if (max_v - min_v).abs() < f64::EPSILON && icon_rule.thresholds.is_none() {
                            1
                        } else if v >= t_high {
                            2
                        } else if v >= t_low {
                            1
                        } else {
                            0
                        };
                    let glyph = pick_icon(icon_rule.kind, tier, icon_rule.reverse);
                    let eval = cells
                        .entry((r, c))
                        .or_insert_with(|| CellFormatEval::new(r, c));
                    eval.icon = Some(glyph);
                    eval.annotate_icon_text = icon_rule.annotate_cell_text;
                    eval.matched_rule_indices.push(rule_idx);
                    if rule.stop_if_true {
                        stopped_cells.insert((r, c), true);
                    }
                }
            }
            ConditionalFormatKind::Highlight(hr) => {
                // Precompute TopN / BottomN thresholds if needed
                let top_threshold = if let HighlightCondition::TopN(n) = hr.condition {
                    if n == 0 {
                        None
                    } else {
                        let mut nums: Vec<f64> = snap.entries.iter().filter_map(|e| e.3).collect();
                        nums.sort_by(|a, b| b.total_cmp(a));
                        if nums.is_empty() {
                            None
                        } else {
                            Some(nums[n.min(nums.len()) - 1])
                        }
                    }
                } else {
                    None
                };

                let bottom_threshold = if let HighlightCondition::BottomN(n) = hr.condition {
                    if n == 0 {
                        None
                    } else {
                        let mut nums: Vec<f64> = snap.entries.iter().filter_map(|e| e.3).collect();
                        nums.sort_by(f64::total_cmp);
                        if nums.is_empty() {
                            None
                        } else {
                            Some(nums[n.min(nums.len()) - 1])
                        }
                    }
                } else {
                    None
                };

                for (r, c, text, num_opt) in &snap.entries {
                    let key = (*r, *c);
                    if *stopped_cells.get(&key).unwrap_or(&false) {
                        continue;
                    }
                    let matched = match &hr.condition {
                        HighlightCondition::GreaterThan(v) => num_opt.is_some_and(|n| n > *v),
                        HighlightCondition::LessThan(v) => num_opt.is_some_and(|n| n < *v),
                        HighlightCondition::Between(a, b) => {
                            let (lo, hi) = if a <= b { (*a, *b) } else { (*b, *a) };
                            num_opt.is_some_and(|n| n >= lo && n <= hi)
                        }
                        HighlightCondition::Equals(target) => {
                            text.to_lowercase() == target.trim().to_lowercase()
                        }
                        HighlightCondition::ContainsText(needle) => {
                            text.to_lowercase().contains(&needle.trim().to_lowercase())
                        }
                        HighlightCondition::DuplicateValues => {
                            !text.is_empty()
                                && snap
                                    .text_counts
                                    .get(&text.to_lowercase())
                                    .copied()
                                    .unwrap_or(0)
                                    >= 2
                        }
                        HighlightCondition::UniqueValues => {
                            !text.is_empty()
                                && snap
                                    .text_counts
                                    .get(&text.to_lowercase())
                                    .copied()
                                    .unwrap_or(0)
                                    == 1
                        }
                        HighlightCondition::TopN(_) => match (*num_opt, top_threshold) {
                            (Some(v), Some(t)) => v >= t,
                            _ => false,
                        },
                        HighlightCondition::BottomN(_) => match (*num_opt, bottom_threshold) {
                            (Some(v), Some(t)) => v <= t,
                            _ => false,
                        },
                        HighlightCondition::AboveAverage => match (*num_opt, snap.numeric_mean) {
                            (Some(v), Some(avg)) => v > avg,
                            _ => false,
                        },
                        HighlightCondition::BelowAverage => match (*num_opt, snap.numeric_mean) {
                            (Some(v), Some(avg)) => v < avg,
                            _ => false,
                        },
                    };

                    if matched {
                        let eval = cells
                            .entry(key)
                            .or_insert_with(|| CellFormatEval::new(*r, *c));
                        if let Some(bg) = hr.style.background_color {
                            eval.background_color = Some(bg);
                        }
                        if let Some(fg) = hr.style.text_color {
                            eval.text_color = Some(fg);
                        }
                        if let Some(b) = hr.style.bold {
                            eval.bold = Some(b);
                        }
                        if let Some(it) = hr.style.italic {
                            eval.italic = Some(it);
                        }
                        eval.matched_rule_indices.push(rule_idx);
                        if rule.stop_if_true {
                            stopped_cells.insert(key, true);
                        }
                    }
                }
            }
        }
    }

    Ok(ConditionalFormatReport {
        cells,
        border_fills_created: 0,
        char_shapes_created: 0,
    })
}

/// Evaluate conditional formatting rules and mutate `table` and `doc_info` cleanly.
///
/// - Background colors register/reuse [`crate::model::BorderFill`] entries in `doc_info`
///   preserving each cell's existing border edges, and update `cell.border_fill_id`.
/// - Text color / bold / italic overrides register/reuse [`crate::model::CharShape`] entries
///   in `doc_info` and update every run in the cell.
/// - Icon set rules with `annotate_cell_text == true` prepend the icon glyph to the cell text.
pub fn apply_conditional_formatting(
    table: &mut Table,
    doc_info: &mut DocInfo,
    rules: &[ConditionalFormatRule],
) -> Result<ConditionalFormatReport> {
    let mut report = evaluate_conditional_formatting(table, rules)?;
    let initial_bf = doc_info.border_fills.len();
    let initial_cs = doc_info.char_shapes.len();

    for (&(r, c), eval) in &report.cells {
        let Some(cell) = table.cell_mut(r, c) else {
            continue;
        };

        if let Some(bg) = eval.background_color {
            let new_bf_id = ensure_border_fill_with_bg(doc_info, cell.border_fill_id, Some(bg));
            cell.border_fill_id = new_bf_id;
        }

        if eval.text_color.is_some() || eval.bold.is_some() || eval.italic.is_some() {
            for para in &mut cell.paragraphs {
                for run in &mut para.runs {
                    let new_cs_id = ensure_char_shape_override(
                        doc_info,
                        run.char_shape_id,
                        eval.text_color,
                        eval.bold,
                        eval.italic,
                    );
                    run.char_shape_id = new_cs_id;
                }
            }
        }

        if eval.annotate_icon_text
            && let Some(glyph) = eval.icon
        {
            let existing = cell.plain_text();
            let prefix = format!("{} ", glyph.symbol());
            if !existing.starts_with(&prefix) {
                set_cell_text(cell, format!("{prefix}{existing}"));
            }
        }
    }

    report.border_fills_created = doc_info.border_fills.len().saturating_sub(initial_bf);
    report.char_shapes_created = doc_info.char_shapes.len().saturating_sub(initial_cs);
    Ok(report)
}
