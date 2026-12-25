//! Pure-vector Conditional Formatting Icon Sets painter (`visual_fx::icon_sets`).
//!
//! Emits crisp, resolution-independent Paint IR v2 vector commands (`FillPath`, `StrokePath`,
//! `DrawEllipse`, `FillRect`, `StrokeLine`) for all 10 institutional icon families:
//! 1. [`IconSetFamily::Arrows3`] — 3-tier directional arrows (Down, Right, Up)
//! 2. [`IconSetFamily::Arrows4`] — 4-tier directional arrows (Down, Down-Right, Up-Right, Up)
//! 3. [`IconSetFamily::Arrows5`] — 5-tier directional arrows (Down, Down-Right, Right, Up-Right, Up)
//! 4. [`IconSetFamily::TrafficLights3`] — 3-tier unrimmed traffic lights with specular highlight
//! 5. [`IconSetFamily::TrafficLightsRimmed`] — 3-tier dark-bezel rimmed traffic lights
//! 6. [`IconSetFamily::Signs3`] — 3-tier colorblind-safe signs (Red diamond, Yellow triangle, Green circle)
//! 7. [`IconSetFamily::Flags3`] — 3-tier waving pennant flags on crisp poles
//! 8. [`IconSetFamily::Stars3`] — 3-tier 5-pointed stars (Empty, Half-gold, Full-gold)
//! 9. [`IconSetFamily::Ratings4`] — 4-tier ascending signal-strength bar meters
//! 10. [`IconSetFamily::HarveyQuarters5`] — 5-tier Harvey ball pie quarters (0%, 25%, 50%, 75%, 100%)
//!
//! Supports `Percent`, `Percentile`, and fixed `Number` thresholds with `>=`/`>` operators,
//! `reverse` polarity, `icon_only` text suppression, custom & colorblind-safe palettes,
//! and lossless bridging from `document_core::tables_pro::cond_format`.

use crate::document_core::tables_pro::cond_format::{IconGlyph, IconSetKind};
use crate::paint::{
    ArcMode, BorderLineStyle, FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeStyle, VectorPath,
};
use crate::renderer::table_layout::visual_fx::data_bars_scales::{
    ScaleBound, resolve_scale_bound, sorted_finite_values,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

const ICON_EPS: f64 = 1e-6;

/// All 10 supported pure-vector conditional formatting icon set families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IconSetFamily {
    #[default]
    Arrows3,
    Arrows4,
    Arrows5,
    TrafficLights3,
    TrafficLightsRimmed,
    Signs3,
    Flags3,
    Stars3,
    Ratings4,
    HarveyQuarters5,
}

impl IconSetFamily {
    /// Canonical list of all 10 supported vector icon families.
    pub const ALL: [Self; 10] = [
        Self::Arrows3,
        Self::Arrows4,
        Self::Arrows5,
        Self::TrafficLights3,
        Self::TrafficLightsRimmed,
        Self::Signs3,
        Self::Flags3,
        Self::Stars3,
        Self::Ratings4,
        Self::HarveyQuarters5,
    ];

    /// Number of discrete tiers `0..tier_count()` in this icon family (tier `0` = lowest,
    /// tier `tier_count() - 1` = highest).
    pub const fn tier_count(self) -> usize {
        match self {
            Self::Arrows3
            | Self::TrafficLights3
            | Self::TrafficLightsRimmed
            | Self::Signs3
            | Self::Flags3
            | Self::Stars3 => 3,
            Self::Arrows4 | Self::Ratings4 => 4,
            Self::Arrows5 | Self::HarveyQuarters5 => 5,
        }
    }

    /// Default Office/Hancom percentage cutoffs separating adjacent tiers.
    /// Length is always `tier_count() - 1`.
    pub fn default_percent_thresholds(self) -> Vec<IconThreshold> {
        let cuts: &[f64] = match self.tier_count() {
            3 => &[33.333_333_333_333_336, 66.666_666_666_666_67],
            4 => &[25.0, 50.0, 75.0],
            _ => &[20.0, 40.0, 60.0, 80.0],
        };
        cuts.iter()
            .map(|&p| IconThreshold {
                kind: IconThresholdKind::Percent(p),
                operator: IconThresholdOperator::GreaterOrEqual,
            })
            .collect()
    }

    /// Human-readable semantic label for `(self, tier)` useful for SVG/PDF accessibility tags.
    pub fn tier_label(self, tier: usize) -> &'static str {
        let t = tier.min(self.tier_count().saturating_sub(1));
        match (self, t) {
            (Self::Arrows3, 0) => "arrow-down",
            (Self::Arrows3, 1) => "arrow-right",
            (Self::Arrows3, _) => "arrow-up",
            (Self::Arrows4, 0) => "arrow-down",
            (Self::Arrows4, 1) => "arrow-down-right",
            (Self::Arrows4, 2) => "arrow-up-right",
            (Self::Arrows4, _) => "arrow-up",
            (Self::Arrows5, 0) => "arrow-down",
            (Self::Arrows5, 1) => "arrow-down-right",
            (Self::Arrows5, 2) => "arrow-right",
            (Self::Arrows5, 3) => "arrow-up-right",
            (Self::Arrows5, _) => "arrow-up",
            (Self::TrafficLights3, 0) => "traffic-red",
            (Self::TrafficLights3, 1) => "traffic-yellow",
            (Self::TrafficLights3, _) => "traffic-green",
            (Self::TrafficLightsRimmed, 0) => "traffic-rimmed-red",
            (Self::TrafficLightsRimmed, 1) => "traffic-rimmed-yellow",
            (Self::TrafficLightsRimmed, _) => "traffic-rimmed-green",
            (Self::Signs3, 0) => "sign-red-diamond",
            (Self::Signs3, 1) => "sign-yellow-triangle",
            (Self::Signs3, _) => "sign-green-circle",
            (Self::Flags3, 0) => "flag-red",
            (Self::Flags3, 1) => "flag-yellow",
            (Self::Flags3, _) => "flag-green",
            (Self::Stars3, 0) => "star-empty",
            (Self::Stars3, 1) => "star-half",
            (Self::Stars3, _) => "star-full",
            (Self::Ratings4, 0) => "rating-1-of-4",
            (Self::Ratings4, 1) => "rating-2-of-4",
            (Self::Ratings4, 2) => "rating-3-of-4",
            (Self::Ratings4, _) => "rating-4-of-4",
            (Self::HarveyQuarters5, 0) => "harvey-0pct",
            (Self::HarveyQuarters5, 1) => "harvey-25pct",
            (Self::HarveyQuarters5, 2) => "harvey-50pct",
            (Self::HarveyQuarters5, 3) => "harvey-75pct",
            (Self::HarveyQuarters5, _) => "harvey-100pct",
        }
    }

    /// Map legacy `tables_pro::cond_format::IconSetKind` onto its 3-tier vector family.
    pub const fn from_cond_format_kind(kind: IconSetKind) -> Self {
        match kind {
            IconSetKind::TrafficLights => Self::TrafficLights3,
            IconSetKind::Arrows => Self::Arrows3,
            IconSetKind::Stars => Self::Stars3,
        }
    }
}

/// Bridge a resolved `tables_pro::cond_format::IconGlyph` into `(IconSetFamily, tier)`.
pub const fn icon_family_and_tier_from_cond_format(glyph: IconGlyph) -> (IconSetFamily, usize) {
    match glyph {
        IconGlyph::TrafficRed => (IconSetFamily::TrafficLights3, 0),
        IconGlyph::TrafficYellow => (IconSetFamily::TrafficLights3, 1),
        IconGlyph::TrafficGreen => (IconSetFamily::TrafficLights3, 2),
        IconGlyph::ArrowDown => (IconSetFamily::Arrows3, 0),
        IconGlyph::ArrowRight => (IconSetFamily::Arrows3, 1),
        IconGlyph::ArrowUp => (IconSetFamily::Arrows3, 2),
        IconGlyph::StarEmpty => (IconSetFamily::Stars3, 0),
        IconGlyph::StarHalf => (IconSetFamily::Stars3, 1),
        IconGlyph::StarFull => (IconSetFamily::Stars3, 2),
    }
}

/// Comparison operator used when testing a cell value against a tier cutoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IconThresholdOperator {
    #[default]
    GreaterOrEqual,
    GreaterThan,
}

/// Threshold basis for an icon tier boundary.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum IconThresholdKind {
    /// Percentage in `[0.0, 100.0]` of observed `[min, max]` range.
    Percent(f64),
    /// Sample R-7 percentile in `[0.0, 100.0]`.
    Percentile(f64),
    /// Fixed numeric cutoff.
    Number(f64),
}

impl IconThresholdKind {
    fn to_scale_bound(self) -> ScaleBound {
        match self {
            Self::Percent(p) => ScaleBound::Percent(p),
            Self::Percentile(p) => ScaleBound::Percentile(p),
            Self::Number(n) => ScaleBound::Number(n),
        }
    }
}

/// Single tier cutoff threshold in an [`IconSetSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconThreshold {
    pub kind: IconThresholdKind,
    #[serde(default)]
    pub operator: IconThresholdOperator,
}

impl IconThreshold {
    pub const fn percent_gte(p: f64) -> Self {
        Self {
            kind: IconThresholdKind::Percent(p),
            operator: IconThresholdOperator::GreaterOrEqual,
        }
    }

    pub const fn percentile_gte(p: f64) -> Self {
        Self {
            kind: IconThresholdKind::Percentile(p),
            operator: IconThresholdOperator::GreaterOrEqual,
        }
    }

    pub const fn number_gte(n: f64) -> Self {
        Self {
            kind: IconThresholdKind::Number(n),
            operator: IconThresholdOperator::GreaterOrEqual,
        }
    }

    pub const fn number_gt(n: f64) -> Self {
        Self {
            kind: IconThresholdKind::Number(n),
            operator: IconThresholdOperator::GreaterThan,
        }
    }
}

/// Color palette used to paint vector icon families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconPalette {
    /// Highest / positive tier accent (e.g. emerald green).
    pub high: PaintColor,
    /// Upper-mid tier accent (used in 4- and 5-tier sets).
    pub mid_high: PaintColor,
    /// Middle / neutral tier accent (e.g. warm amber/gold).
    pub mid: PaintColor,
    /// Lower-mid tier accent (used in 4- and 5-tier sets).
    pub mid_low: PaintColor,
    /// Lowest / negative tier accent (e.g. crimson red).
    pub low: PaintColor,
    /// Accent color for ratings/Harvey fills.
    pub meter_fill: PaintColor,
    /// Unfilled / inactive element color (e.g. empty star half, inactive signal bars).
    pub inactive: PaintColor,
    /// Crisp vector stroke outline color.
    pub outline: PaintColor,
    /// Outer dark housing bezel color for [`IconSetFamily::TrafficLightsRimmed`].
    pub bezel: PaintColor,
    /// Specular gloss highlight color for circular lights.
    pub specular: PaintColor,
}

impl Default for IconPalette {
    fn default() -> Self {
        Self::office_classic()
    }
}

impl IconPalette {
    /// Classic high-contrast Office / Hancom conditional icon palette.
    pub const fn office_classic() -> Self {
        Self {
            high: PaintColor::rgb(34, 154, 72),
            mid_high: PaintColor::rgb(132, 189, 54),
            mid: PaintColor::rgb(234, 179, 8),
            mid_low: PaintColor::rgb(245, 130, 32),
            low: PaintColor::rgb(217, 48, 37),
            meter_fill: PaintColor::rgb(37, 99, 235),
            inactive: PaintColor::rgb(209, 213, 219),
            outline: PaintColor::rgb(55, 65, 81),
            bezel: PaintColor::rgb(31, 41, 55),
            specular: PaintColor::rgba(255, 255, 255, 170),
        }
    }

    /// Okabe-Ito inspired colorblind-safe palette (Blue -> Amber -> Vermilion).
    pub const fn colorblind_safe() -> Self {
        Self {
            high: PaintColor::rgb(0, 114, 178),
            mid_high: PaintColor::rgb(86, 180, 233),
            mid: PaintColor::rgb(230, 159, 0),
            mid_low: PaintColor::rgb(213, 94, 0),
            low: PaintColor::rgb(204, 121, 167),
            meter_fill: PaintColor::rgb(0, 114, 178),
            inactive: PaintColor::rgb(215, 220, 226),
            outline: PaintColor::rgb(38, 44, 54),
            bezel: PaintColor::rgb(30, 36, 46),
            specular: PaintColor::rgba(255, 255, 255, 165),
        }
    }

    /// Monochrome print-safe slate grayscale palette.
    pub const fn monochrome() -> Self {
        Self {
            high: PaintColor::rgb(31, 41, 55),
            mid_high: PaintColor::rgb(75, 85, 99),
            mid: PaintColor::rgb(107, 114, 128),
            mid_low: PaintColor::rgb(156, 163, 175),
            low: PaintColor::rgb(196, 202, 210),
            meter_fill: PaintColor::rgb(31, 41, 55),
            inactive: PaintColor::rgb(229, 231, 235),
            outline: PaintColor::rgb(17, 24, 39),
            bezel: PaintColor::rgb(17, 24, 39),
            specular: PaintColor::rgba(255, 255, 255, 140),
        }
    }

    /// Resolve tier color for a 3-, 4-, or 5-tier scale.
    pub const fn color_for_tier(self, tier_count: usize, tier: usize) -> PaintColor {
        match (tier_count, tier) {
            (3, 0) => self.low,
            (3, 1) => self.mid,
            (3, _) => self.high,
            (4, 0) => self.low,
            (4, 1) => self.mid_low,
            (4, 2) => self.mid_high,
            (4, _) => self.high,
            (_, 0) => self.low,
            (_, 1) => self.mid_low,
            (_, 2) => self.mid,
            (_, 3) => self.mid_high,
            _ => self.high,
        }
    }
}

/// Horizontal placement of the icon inside the cell rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IconAlignment {
    #[default]
    Left,
    Center,
    Right,
}

/// Complete specification for a conditional formatting vector Icon Set rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconSetSpec {
    pub family: IconSetFamily,
    /// Optional explicit cutoffs (length `family.tier_count() - 1`). When empty, uses
    /// [`IconSetFamily::default_percent_thresholds`].
    #[serde(default)]
    pub thresholds: Vec<IconThreshold>,
    /// Invert low/high tier assignment (e.g. lower latency = green arrow up).
    #[serde(default)]
    pub reverse: bool,
    /// Hide the numeric cell text and center the icon when `true`.
    #[serde(default)]
    pub icon_only: bool,
    #[serde(default)]
    pub alignment: IconAlignment,
    pub inset_x_px: f64,
    pub inset_y_px: f64,
    pub min_icon_size_px: f64,
    pub max_icon_size_px: f64,
    pub text_gap_px: f64,
    pub stroke_width_px: f64,
    #[serde(default)]
    pub palette: IconPalette,
}

impl Default for IconSetSpec {
    fn default() -> Self {
        Self::new(IconSetFamily::Arrows3)
    }
}

impl IconSetSpec {
    pub fn new(family: IconSetFamily) -> Self {
        Self {
            family,
            thresholds: Vec::new(),
            reverse: false,
            icon_only: false,
            alignment: IconAlignment::Left,
            inset_x_px: 3.0,
            inset_y_px: 2.0,
            min_icon_size_px: 8.0,
            max_icon_size_px: 16.0,
            text_gap_px: 4.0,
            stroke_width_px: 0.85,
            palette: IconPalette::office_classic(),
        }
    }

    pub fn with_reverse(mut self, reverse: bool) -> Self {
        self.reverse = reverse;
        self
    }

    pub fn with_icon_only(mut self, icon_only: bool) -> Self {
        self.icon_only = icon_only;
        self
    }

    pub fn with_thresholds(mut self, thresholds: Vec<IconThreshold>) -> Self {
        self.thresholds = thresholds;
        self
    }

    pub fn with_palette(mut self, palette: IconPalette) -> Self {
        self.palette = palette;
        self
    }

    pub fn with_alignment(mut self, alignment: IconAlignment) -> Self {
        self.alignment = alignment;
        self
    }
}

/// Resolved icon assignment and layout box for a single table cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedIconCell {
    pub row: usize,
    pub col: usize,
    pub value: f64,
    pub family: IconSetFamily,
    /// Resolved tier index in `0..family.tier_count()` (already taking `reverse` into account).
    pub tier: usize,
    /// Square icon bounding box strictly inside the cell rectangle.
    pub icon_box: RectPx,
    /// Horizontal reservation (px) to shift left-aligned cell text clear of the icon.
    pub reserved_text_inset_left: f64,
    /// Horizontal reservation (px) to shift right-aligned cell text clear of the icon.
    pub reserved_text_inset_right: f64,
    pub suppress_value_text: bool,
}

/// Compute the square icon bounding box inside `cell_rect` plus left/right text reservations.
pub fn compute_icon_slot_rect(cell_rect: RectPx, spec: &IconSetSpec) -> (RectPx, f64, f64) {
    let w = if cell_rect.width.is_finite() {
        cell_rect.width.max(0.0)
    } else {
        0.0
    };
    let h = if cell_rect.height.is_finite() {
        cell_rect.height.max(0.0)
    } else {
        0.0
    };
    let x = if cell_rect.x.is_finite() {
        cell_rect.x
    } else {
        0.0
    };
    let y = if cell_rect.y.is_finite() {
        cell_rect.y
    } else {
        0.0
    };

    if w <= ICON_EPS || h <= ICON_EPS {
        return (
            RectPx {
                x,
                y,
                width: 0.0,
                height: 0.0,
            },
            0.0,
            0.0,
        );
    }

    let ix = if spec.inset_x_px.is_finite() {
        spec.inset_x_px.max(0.0).min(w * 0.4)
    } else {
        0.0
    };
    let iy = if spec.inset_y_px.is_finite() {
        spec.inset_y_px.max(0.0).min(h * 0.4)
    } else {
        0.0
    };
    let inner_w = (w - 2.0 * ix).max(0.0);
    let inner_h = (h - 2.0 * iy).max(0.0);

    let max_dim = if spec.max_icon_size_px.is_finite() && spec.max_icon_size_px > 0.0 {
        spec.max_icon_size_px
    } else {
        16.0
    };
    let min_dim = if spec.min_icon_size_px.is_finite() && spec.min_icon_size_px > 0.0 {
        spec.min_icon_size_px.min(max_dim)
    } else {
        6.0
    };

    let avail = inner_w.min(inner_h);
    let size = if avail >= min_dim {
        avail.min(max_dim)
    } else {
        avail
    };

    let effective_align = if spec.icon_only {
        IconAlignment::Center
    } else {
        spec.alignment
    };

    let icon_x = match effective_align {
        IconAlignment::Left => x + ix,
        IconAlignment::Center => x + (w - size) * 0.5,
        IconAlignment::Right => (x + w - ix - size).max(x),
    };
    let icon_y = y + (h - size) * 0.5;
    let gap = if spec.text_gap_px.is_finite() && spec.text_gap_px > 0.0 {
        spec.text_gap_px
    } else {
        0.0
    };

    let (res_l, res_r) = if spec.icon_only {
        (0.0, 0.0)
    } else {
        match effective_align {
            IconAlignment::Left => (ix + size + gap, 0.0),
            IconAlignment::Right => (0.0, ix + size + gap),
            IconAlignment::Center => (0.0, 0.0),
        }
    };

    (
        RectPx {
            x: icon_x,
            y: icon_y,
            width: size.max(0.0),
            height: size.max(0.0),
        },
        res_l,
        res_r,
    )
}

/// Evaluate tier index `0..family.tier_count()` for a single numeric value against resolved
/// cutoffs `(cutoff_value, operator)`.
pub fn classify_icon_tier(
    value: f64,
    resolved_cutoffs: &[(f64, IconThresholdOperator)],
    tier_count: usize,
    reverse: bool,
    all_values_equal: bool,
    has_explicit_number_thresholds: bool,
) -> usize {
    let max_tier = tier_count.saturating_sub(1);
    let raw_tier = if all_values_equal && !has_explicit_number_thresholds {
        // When all numbers in a range are identical under relative thresholds, pick middle tier.
        max_tier / 2
    } else {
        let mut tier = 0usize;
        for &(cutoff, op) in resolved_cutoffs {
            let passes = match op {
                IconThresholdOperator::GreaterOrEqual => value >= cutoff,
                IconThresholdOperator::GreaterThan => value > cutoff,
            };
            if passes {
                tier += 1;
            }
        }
        tier.min(max_tier)
    };

    if reverse {
        max_tier.saturating_sub(raw_tier)
    } else {
        raw_tier
    }
}

/// Evaluate an [`IconSetSpec`] over a batch of `(row, col, cell_rect, value)` cells.
pub fn evaluate_icon_set_range(
    spec: &IconSetSpec,
    cells: &[(usize, usize, RectPx, f64)],
) -> Vec<ResolvedIconCell> {
    let raw_vals: Vec<f64> = cells.iter().map(|&(_, _, _, v)| v).collect();
    let sorted = sorted_finite_values(&raw_vals);
    if sorted.is_empty() {
        return Vec::new();
    }

    let tier_count = spec.family.tier_count();
    let needed_cuts = tier_count.saturating_sub(1);
    let active_thresholds = if spec.thresholds.len() == needed_cuts {
        spec.thresholds.clone()
    } else {
        spec.family.default_percent_thresholds()
    };

    let has_explicit_numbers = active_thresholds
        .iter()
        .any(|t| matches!(t.kind, IconThresholdKind::Number(_)));
    let all_equal = (sorted[sorted.len() - 1] - sorted[0]).abs() <= ICON_EPS;

    let mut cutoffs: Vec<(f64, IconThresholdOperator)> = Vec::with_capacity(needed_cuts);
    for th in &active_thresholds {
        let v = resolve_scale_bound(th.kind.to_scale_bound(), &sorted).unwrap_or(sorted[0]);
        cutoffs.push((v, th.operator));
    }
    cutoffs.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut out = Vec::with_capacity(cells.len());
    for &(row, col, rect, value) in cells {
        if !value.is_finite() {
            continue;
        }
        let tier = classify_icon_tier(
            value,
            &cutoffs,
            tier_count,
            spec.reverse,
            all_equal,
            has_explicit_numbers,
        );
        let (icon_box, res_l, res_r) = compute_icon_slot_rect(rect, spec);
        out.push(ResolvedIconCell {
            row,
            col,
            value,
            family: spec.family,
            tier,
            icon_box,
            reserved_text_inset_left: res_l,
            reserved_text_inset_right: res_r,
            suppress_value_text: spec.icon_only,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Pure-Vector Glyph Painters for All 10 Icon Families
// ---------------------------------------------------------------------------

/// Emit pure-vector Paint IR v2 commands for any `(family, tier)` inside `icon_box`.
///
/// Every emitted command is guaranteed to have finite coordinates and non-negative dimensions
/// bounded cleanly inside `icon_box`.
pub fn emit_icon_glyph_commands(
    family: IconSetFamily,
    tier: usize,
    icon_box: RectPx,
    palette: &IconPalette,
    stroke_width_px: f64,
) -> Vec<PaintCommand> {
    if !icon_box.x.is_finite()
        || !icon_box.y.is_finite()
        || !icon_box.width.is_finite()
        || !icon_box.height.is_finite()
        || icon_box.width <= ICON_EPS
        || icon_box.height <= ICON_EPS
    {
        return Vec::new();
    }

    let clamped_tier = tier.min(family.tier_count().saturating_sub(1));
    let size = icon_box.width.min(icon_box.height);
    let cx = icon_box.x + icon_box.width * 0.5;
    let cy = icon_box.y + icon_box.height * 0.5;
    let r = size * 0.44;
    let sw = if stroke_width_px.is_finite() && stroke_width_px > 0.0 {
        stroke_width_px.min(size * 0.14).max(0.35)
    } else {
        (size * 0.065).clamp(0.4, 1.2)
    };

    match family {
        IconSetFamily::Arrows3 => {
            // 0 = Down (+PI/2), 1 = Right (0), 2 = Up (-PI/2)
            let angle = match clamped_tier {
                0 => FRAC_PI_2,
                1 => 0.0,
                _ => -FRAC_PI_2,
            };
            let fill = palette.color_for_tier(3, clamped_tier);
            emit_arrow_glyph(cx, cy, r, angle, fill, palette.outline, sw)
        }
        IconSetFamily::Arrows4 => {
            // 0 = Down (+PI/2), 1 = Down-Right (+PI/4), 2 = Up-Right (-PI/4), 3 = Up (-PI/2)
            let angle = match clamped_tier {
                0 => FRAC_PI_2,
                1 => FRAC_PI_4,
                2 => -FRAC_PI_4,
                _ => -FRAC_PI_2,
            };
            let fill = palette.color_for_tier(4, clamped_tier);
            emit_arrow_glyph(cx, cy, r, angle, fill, palette.outline, sw)
        }
        IconSetFamily::Arrows5 => {
            // 0 = Down, 1 = Down-Right, 2 = Right, 3 = Up-Right, 4 = Up
            let angle = match clamped_tier {
                0 => FRAC_PI_2,
                1 => FRAC_PI_4,
                2 => 0.0,
                3 => -FRAC_PI_4,
                _ => -FRAC_PI_2,
            };
            let fill = palette.color_for_tier(5, clamped_tier);
            emit_arrow_glyph(cx, cy, r, angle, fill, palette.outline, sw)
        }
        IconSetFamily::TrafficLights3 => {
            let fill = palette.color_for_tier(3, clamped_tier);
            emit_traffic_light(cx, cy, r, fill, palette, sw, false)
        }
        IconSetFamily::TrafficLightsRimmed => {
            let fill = palette.color_for_tier(3, clamped_tier);
            emit_traffic_light(cx, cy, r, fill, palette, sw, true)
        }
        IconSetFamily::Signs3 => emit_sign_3(cx, cy, r, clamped_tier, palette, sw),
        IconSetFamily::Flags3 => {
            let fill = palette.color_for_tier(3, clamped_tier);
            emit_flag_glyph(icon_box, fill, palette.outline, sw)
        }
        IconSetFamily::Stars3 => emit_star_3(cx, cy, r, clamped_tier, palette, sw),
        IconSetFamily::Ratings4 => emit_ratings_4(icon_box, clamped_tier + 1, palette, sw),
        IconSetFamily::HarveyQuarters5 => emit_harvey_quarter(cx, cy, r, clamped_tier, palette, sw),
    }
}

/// Convenience emitter for a [`ResolvedIconCell`].
pub fn emit_resolved_icon_cell(
    cell: &ResolvedIconCell,
    palette: &IconPalette,
    stroke_width_px: f64,
) -> Vec<PaintCommand> {
    emit_icon_glyph_commands(
        cell.family,
        cell.tier,
        cell.icon_box,
        palette,
        stroke_width_px,
    )
}

/// Emit a crisp 7-vertex directional arrow rotated by `angle_rad` (`0` = right, `-PI/2` = up,
/// `+PI/2` = down in screen Y-down coordinates).
fn emit_arrow_glyph(
    cx: f64,
    cy: f64,
    radius: f64,
    angle_rad: f64,
    fill: PaintColor,
    outline: PaintColor,
    stroke_width: f64,
) -> Vec<PaintCommand> {
    // Canonical right-pointing arrow in normalized `[-1.0, 1.0]` coordinates.
    const UNIT_ARROW: [(f64, f64); 7] = [
        (1.00, 0.00),   // Tip
        (0.06, -0.88),  // Upper barb tip
        (0.06, -0.36),  // Upper neck
        (-0.92, -0.36), // Upper tail
        (-0.92, 0.36),  // Lower tail
        (0.06, 0.36),   // Lower neck
        (0.06, 0.88),   // Lower barb tip
    ];

    let (sin_a, cos_a) = angle_rad.sin_cos();
    let pts: Vec<(f64, f64)> = UNIT_ARROW
        .iter()
        .map(|&(ux, uy)| {
            let rx = ux * cos_a - uy * sin_a;
            let ry = ux * sin_a + uy * cos_a;
            (cx + rx * radius, cy + ry * radius)
        })
        .collect();

    let path = VectorPath::from_polygon(&pts, true);
    vec![
        PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(fill),
        },
        PaintCommand::StrokePath {
            path,
            stroke: StrokeStyle {
                width: stroke_width,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            color: outline,
        },
    ]
}

/// Emit either an unrimmed or dark-bezel rimmed circular traffic light with subtle specular gloss.
fn emit_traffic_light(
    cx: f64,
    cy: f64,
    radius: f64,
    fill: PaintColor,
    palette: &IconPalette,
    stroke_width: f64,
    rimmed: bool,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::with_capacity(4);
    let lens_r = if rimmed {
        // Dark rounded square / circular outer bezel housing + inner metallic ring.
        let housing_half = radius * 1.05;
        let housing_path = VectorPath::from_rounded_rect(
            cx - housing_half,
            cy - housing_half,
            housing_half * 2.0,
            housing_half * 2.0,
            housing_half * 0.42,
            housing_half * 0.42,
        );
        cmds.push(PaintCommand::FillPath {
            path: housing_path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(palette.bezel),
        });
        cmds.push(PaintCommand::StrokePath {
            path: housing_path,
            stroke: StrokeStyle::solid((stroke_width * 0.8).max(0.35)),
            color: palette.outline,
        });
        radius * 0.72
    } else {
        radius * 0.94
    };

    // Main circular colored lens.
    cmds.push(PaintCommand::DrawEllipse {
        cx,
        cy,
        rx: lens_r,
        ry: lens_r,
        fill: Some(PaintBrush::solid(fill)),
        stroke: Some((
            StrokeStyle::solid(stroke_width),
            if rimmed {
                palette.inactive
            } else {
                fill.darken(0.28)
            },
        )),
    });

    // Subtle upper-left specular dot for crisp visual depth.
    let spec_r = (lens_r * 0.28).max(0.5);
    cmds.push(PaintCommand::DrawEllipse {
        cx: cx - lens_r * 0.28,
        cy: cy - lens_r * 0.28,
        rx: spec_r,
        ry: spec_r * 0.75,
        fill: Some(PaintBrush::solid(palette.specular)),
        stroke: None,
    });

    cmds
}

/// Emit colorblind-safe 3-Sign glyphs:
/// - Tier 0: Red diamond
/// - Tier 1: Yellow upright triangle
/// - Tier 2: Green circle
fn emit_sign_3(
    cx: f64,
    cy: f64,
    radius: f64,
    tier: usize,
    palette: &IconPalette,
    stroke_width: f64,
) -> Vec<PaintCommand> {
    let stroke = StrokeStyle {
        width: stroke_width,
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    };

    match tier {
        0 => {
            // Red diamond
            let pts = [
                (cx, cy - radius),
                (cx + radius, cy),
                (cx, cy + radius),
                (cx - radius, cy),
            ];
            let path = VectorPath::from_polygon(&pts, true);
            vec![
                PaintCommand::FillPath {
                    path: path.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::solid(palette.low),
                },
                PaintCommand::StrokePath {
                    path,
                    stroke,
                    color: palette.low.darken(0.32),
                },
            ]
        }
        1 => {
            // Yellow upright equilateral-proportioned triangle
            let top = (cx, cy - radius * 0.96);
            let br = (cx + radius * 0.98, cy + radius * 0.82);
            let bl = (cx - radius * 0.98, cy + radius * 0.82);
            let path = VectorPath::from_polygon(&[top, br, bl], true);
            vec![
                PaintCommand::FillPath {
                    path: path.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::solid(palette.mid),
                },
                PaintCommand::StrokePath {
                    path,
                    stroke,
                    color: palette.mid.darken(0.35),
                },
            ]
        }
        _ => {
            // Green circle
            let r = radius * 0.92;
            vec![PaintCommand::DrawEllipse {
                cx,
                cy,
                rx: r,
                ry: r,
                fill: Some(PaintBrush::solid(palette.high)),
                stroke: Some((stroke, palette.high.darken(0.30))),
            }]
        }
    }
}

/// Emit a crisp waving pennant flag glyph with pole, finial knob, and Bezier cloth banner.
fn emit_flag_glyph(
    icon_box: RectPx,
    fill: PaintColor,
    outline: PaintColor,
    stroke_width: f64,
) -> Vec<PaintCommand> {
    let size = icon_box.width.min(icon_box.height);
    let x0 = icon_box.x + (icon_box.width - size) * 0.5;
    let y0 = icon_box.y + (icon_box.height - size) * 0.5;

    let pole_x = x0 + size * 0.24;
    let pole_top = y0 + size * 0.14;
    let pole_bot = y0 + size * 0.90;

    let flag_right = x0 + size * 0.88;
    let flag_top = y0 + size * 0.18;
    let flag_mid_y = y0 + size * 0.58;
    let wave_amp = size * 0.08;

    let mut cloth = VectorPath::with_capacity(6);
    cloth
        .move_to(pole_x, flag_top)
        .cubic_to(
            pole_x + (flag_right - pole_x) * 0.38,
            flag_top - wave_amp,
            pole_x + (flag_right - pole_x) * 0.66,
            flag_top + wave_amp,
            flag_right,
            flag_top + wave_amp * 0.4,
        )
        .line_to(flag_right, flag_mid_y + wave_amp * 0.4)
        .cubic_to(
            pole_x + (flag_right - pole_x) * 0.66,
            flag_mid_y + wave_amp,
            pole_x + (flag_right - pole_x) * 0.38,
            flag_mid_y - wave_amp,
            pole_x,
            flag_mid_y,
        )
        .close();

    let pole_w = (stroke_width * 1.35).clamp(0.8, 2.0);
    let finial_r = (pole_w * 0.75).max(0.6);

    vec![
        PaintCommand::FillPath {
            path: cloth.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(fill),
        },
        PaintCommand::StrokePath {
            path: cloth,
            stroke: StrokeStyle {
                width: (stroke_width * 0.85).max(0.35),
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            color: fill.darken(0.30),
        },
        PaintCommand::StrokeLine {
            x1: pole_x,
            y1: pole_top,
            x2: pole_x,
            y2: pole_bot,
            stroke: StrokeStyle {
                width: pole_w,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            color: outline,
            border_style: BorderLineStyle::Solid,
        },
        PaintCommand::DrawEllipse {
            cx: pole_x,
            cy: pole_top,
            rx: finial_r,
            ry: finial_r,
            fill: Some(PaintBrush::solid(outline)),
            stroke: None,
        },
    ]
}

/// Compute the 10 alternating outer/inner vertices of a 5-pointed star centered at `(cx, cy)`.
pub fn five_point_star_vertices(cx: f64, cy: f64, outer_r: f64, inner_r: f64) -> [(f64, f64); 10] {
    let mut pts = [(0.0, 0.0); 10];
    for (i, slot) in pts.iter_mut().enumerate() {
        // Start at 12 o'clock (-PI/2) and step clockwise by 36° (TAU / 10).
        let angle = -FRAC_PI_2 + (i as f64) * (TAU / 10.0);
        let r = if i.is_multiple_of(2) {
            outer_r
        } else {
            inner_r
        };
        let (s, c) = angle.sin_cos();
        *slot = (cx + r * c, cy + r * s);
    }
    pts
}

/// Emit 3-tier 5-pointed star icon:
/// - Tier 0: Empty star (inactive light fill + outline)
/// - Tier 1: Half-filled star (exact left-half gold polygon + right-half silver polygon + outline)
/// - Tier 2: Full gold star + outline
fn emit_star_3(
    cx: f64,
    cy: f64,
    radius: f64,
    tier: usize,
    palette: &IconPalette,
    stroke_width: f64,
) -> Vec<PaintCommand> {
    let outer_r = radius * 1.04;
    let inner_r = outer_r * 0.42;
    let pts = five_point_star_vertices(cx, cy, outer_r, inner_r);
    let full_star = VectorPath::from_polygon(&pts, true);

    let gold = palette.mid;
    let star_outline = gold.darken(0.35);
    let stroke = StrokeStyle {
        width: stroke_width,
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    };

    match tier {
        0 => vec![
            PaintCommand::FillPath {
                path: full_star.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(palette.inactive.lighten(0.45)),
            },
            PaintCommand::StrokePath {
                path: full_star,
                stroke,
                color: palette.outline,
            },
        ],
        1 => {
            // Exact geometric split along the vertical axis x = cx:
            // pts[0] is top apex (x = cx), pts[5] is bottom inner valley (x = cx)!
            // Left half: [pts[0], pts[5], pts[6], pts[7], pts[8], pts[9]]
            let left_half =
                VectorPath::from_polygon(&[pts[0], pts[5], pts[6], pts[7], pts[8], pts[9]], true);
            vec![
                PaintCommand::FillPath {
                    path: full_star.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::solid(palette.inactive.lighten(0.45)),
                },
                PaintCommand::FillPath {
                    path: left_half,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::solid(gold),
                },
                PaintCommand::StrokePath {
                    path: full_star,
                    stroke,
                    color: star_outline,
                },
            ]
        }
        _ => vec![
            PaintCommand::FillPath {
                path: full_star.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(gold),
            },
            PaintCommand::StrokePath {
                path: full_star,
                stroke,
                color: star_outline,
            },
        ],
    }
}

/// Emit 4-tier ascending signal-strength rating bars (`active_bars` in `1..=4`).
fn emit_ratings_4(
    icon_box: RectPx,
    active_bars: usize,
    palette: &IconPalette,
    stroke_width: f64,
) -> Vec<PaintCommand> {
    let size = icon_box.width.min(icon_box.height);
    let x0 = icon_box.x + (icon_box.width - size) * 0.5;
    let y0 = icon_box.y + (icon_box.height - size) * 0.5;
    let margin = size * 0.08;
    let avail_w = (size - 2.0 * margin).max(1.0);
    let avail_h = (size - 2.0 * margin).max(1.0);

    let bar_count = 4usize;
    let gap = (avail_w * 0.10).max(0.6);
    let bar_w = ((avail_w - gap * ((bar_count - 1) as f64)) / (bar_count as f64)).max(0.8);
    let base_y = y0 + margin + avail_h;

    let mut cmds = Vec::with_capacity(bar_count * 2);
    for idx in 0..bar_count {
        let frac = (idx + 1) as f64 / (bar_count as f64);
        let bh = (avail_h * (0.24 + 0.76 * frac)).max(1.0);
        let bx = x0 + margin + (idx as f64) * (bar_w + gap);
        let by = base_y - bh;
        let is_active = idx < active_bars;
        let fill = if is_active {
            palette.meter_fill
        } else {
            palette.inactive
        };
        let rect = RectPx {
            x: bx,
            y: by,
            width: bar_w,
            height: bh,
        };
        cmds.push(PaintCommand::FillRect {
            rect,
            brush: PaintBrush::solid(fill),
        });
        if is_active {
            cmds.push(PaintCommand::StrokeRect {
                rect,
                stroke: StrokeStyle::solid((stroke_width * 0.65).max(0.3)),
                color: palette.meter_fill.darken(0.25),
            });
        }
    }
    cmds
}

/// Emit 5-tier Harvey ball pie quarters (`quarter_index` in `0..=4` -> `0%, 25%, 50%, 75%, 100%`).
fn emit_harvey_quarter(
    cx: f64,
    cy: f64,
    radius: f64,
    quarter_index: usize,
    palette: &IconPalette,
    stroke_width: f64,
) -> Vec<PaintCommand> {
    let r = radius * 0.94;
    let sw = stroke_width.max(0.5);
    let stroke = StrokeStyle::solid(sw);

    let mut cmds = Vec::with_capacity(3);
    // White/clean circular backdrop with crisp outer outline.
    cmds.push(PaintCommand::DrawEllipse {
        cx,
        cy,
        rx: r,
        ry: r,
        fill: Some(PaintBrush::solid(PaintColor::WHITE)),
        stroke: Some((stroke.clone(), palette.outline)),
    });

    match quarter_index {
        0 => {
            // 0% — empty circle only.
        }
        1..=3 => {
            let sweep = (quarter_index as f64) * FRAC_PI_2;
            let wedge = VectorPath::from_arc(cx, cy, r, r, -FRAC_PI_2, sweep, ArcMode::Pie);
            cmds.push(PaintCommand::FillPath {
                path: wedge,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(palette.meter_fill),
            });
            // Re-stroke the outer perimeter so the pie fill never obscures the crisp rim.
            cmds.push(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx: r,
                ry: r,
                fill: None,
                stroke: Some((stroke, palette.outline)),
            });
        }
        _ => {
            // 100% — completely filled Harvey ball.
            cmds.push(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx: r,
                ry: r,
                fill: Some(PaintBrush::solid(palette.meter_fill)),
                stroke: Some((stroke, palette.outline)),
            });
        }
    }

    cmds
}

/// Helper computing an arrow's pointing angle in degrees for diagnostics/verification.
pub const fn arrow_angle_deg(family: IconSetFamily, tier: usize) -> Option<f64> {
    match (family, tier) {
        (IconSetFamily::Arrows3, 0) => Some(90.0),
        (IconSetFamily::Arrows3, 1) => Some(0.0),
        (IconSetFamily::Arrows3, 2) => Some(-90.0),
        (IconSetFamily::Arrows4, 0) => Some(90.0),
        (IconSetFamily::Arrows4, 1) => Some(45.0),
        (IconSetFamily::Arrows4, 2) => Some(-45.0),
        (IconSetFamily::Arrows4, 3) => Some(-90.0),
        (IconSetFamily::Arrows5, 0) => Some(90.0),
        (IconSetFamily::Arrows5, 1) => Some(45.0),
        (IconSetFamily::Arrows5, 2) => Some(0.0),
        (IconSetFamily::Arrows5, 3) => Some(-45.0),
        (IconSetFamily::Arrows5, 4) => Some(-90.0),
        _ => None,
    }
}

/// Convert degrees to radians (internal utility kept consistent with `PI`).
#[inline]
pub fn deg_to_rad(deg: f64) -> f64 {
    deg * (PI / 180.0)
}
