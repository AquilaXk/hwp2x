//! Exact CSS 2.1 / Hancom Border-Collapse Conflict Matrix, 4-Way Corner Miter Solver,
//! and Diagonal-Border Clipping Engine.
//!
//! Provides:
//! - Strict 6-tier border-collapse conflict resolution:
//!   1. `Hidden` suppresses every other border on the shared edge.
//!   2. Visible (`style != None && width > 0`) beats `None` / zero-width.
//!   3. `StylePriority`: `Double > Solid > Dashed > Dotted > Ridge > Outset > Groove > Inset`
//!      (with all 18 Hancom border styles mapped onto this exact priority lattice).
//!   4. `Width`: thicker border (`HwpUnit`) wins within the same style priority tier.
//!   5. `ElementOrigin`: `Cell > Row > RowGroup > Column > ColumnGroup > Table`.
//!   6. `ReadingOrder`: earlier cell/element in reading order (LTR: top/left, RTL: top/right) wins.
//!      (Plus an optional `Css21WidthFirst` mode where Width precedes StylePriority.)
//! - Full 2D grid conflict matrix supporting `col_span` / `row_span` internal edge suppression.
//! - Exact 4-way corner junction polygon solver (`Miter`, `Bevel`, `Notch`) for 4 incident edges
//!   of arbitrary differing widths and colors, partitioning the junction hub cleanly without
//!   hairline gaps or overdraw.
//! - Liang-Barsky analytical diagonal-border clipper trimming cell diagonals (`Slash`, `Backslash`,
//!   `Cross`, `Fan`, `Crooked`, `CenterLine`) to the exact inner face of asymmetric collapsed borders.

use crate::model::fills::{
    BorderLineStyle as ModelBorderStyle, CenterLineKind, DiagonalShape, DiagonalSpec,
    RichBorderEdge,
};
use crate::paint::commands::{
    BorderLineStyle as PaintBorderStyle, FillRule, PaintBrush, PaintColor, PaintCommand,
    StrokeGeometry, VectorPath,
};
use crate::paint::tree::ClipShape;
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::units::{ColorRef, HwpUnit, RectPx};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

const GEOM_EPS: f64 = 1e-7;

/// Complete CSS 2.1 + Hancom border-collapse line style catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CollapseBorderStyle {
    /// CSS `border-style: hidden` — highest precedence, suppresses all conflicting borders.
    Hidden,
    /// No border (`none`).
    #[default]
    None,
    /// CSS `double` (and Hancom `DoubleSlim`).
    Double,
    /// CSS `solid`.
    Solid,
    /// CSS `dashed` (and Hancom `Dash`).
    Dashed,
    /// CSS `dotted` (and Hancom `Dot`).
    Dotted,
    /// CSS 3D `ridge` (mapped from Hancom `Thick3D`).
    Ridge,
    /// CSS 3D `outset` (mapped from Hancom `Slim3D`).
    Outset,
    /// CSS 3D `groove` (mapped from Hancom `Thick3DReverse`).
    Groove,
    /// CSS 3D `inset` (mapped from Hancom `Slim3DReverse`).
    Inset,
    // Hancom extended border styles
    DashDot,
    DashDotDot,
    LongDash,
    CircleDot,
    SlimThick,
    ThickSlim,
    SlimThickSlim,
    Wave,
    DoubleWave,
}

impl CollapseBorderStyle {
    /// Strict style priority rank implementing:
    /// `Double > Solid > Dashed > Dotted > Ridge > Outset > Groove > Inset > None`.
    ///
    /// Hancom extended styles sit cleanly within their corresponding visual family while
    /// preserving strict separation between the 8 canonical CSS tiers:
    /// - Double family: `80..=89` (`SlimThickSlim`, `DoubleWave`, `SlimThick`, `ThickSlim`, `Double`)
    /// - Solid family: `70..=79` (`Solid`, `Wave`)
    /// - Dashed family: `60..=69` (`LongDash`, `Dashed`, `DashDot`, `DashDotDot`)
    /// - Dotted family: `50..=59` (`CircleDot`, `Dotted`)
    /// - Ridge (`Thick3D`): `40`
    /// - Outset (`Slim3D`): `30`
    /// - Groove (`Thick3DReverse`): `20`
    /// - Inset (`Slim3DReverse`): `10`
    /// - None: `0`
    /// - Hidden: handled separately in Tier 1 (`255`)
    #[inline]
    pub const fn style_priority_rank(self) -> u8 {
        match self {
            Self::Hidden => 255,
            // Double tier (80..89)
            Self::SlimThickSlim => 84,
            Self::DoubleWave => 83,
            Self::SlimThick => 82,
            Self::ThickSlim => 81,
            Self::Double => 80,
            // Solid tier (70..79)
            Self::Solid => 72,
            Self::Wave => 70,
            // Dashed tier (60..69)
            Self::LongDash => 63,
            Self::Dashed => 62,
            Self::DashDot => 61,
            Self::DashDotDot => 60,
            // Dotted tier (50..59)
            Self::CircleDot => 51,
            Self::Dotted => 50,
            // 3D beveled CSS 2.1 tiers in strict order: Ridge > Outset > Groove > Inset
            Self::Ridge => 40,
            Self::Outset => 30,
            Self::Groove => 20,
            Self::Inset => 10,
            Self::None => 0,
        }
    }

    /// True if this style produces visible ink when `width > 0`.
    #[inline]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::None | Self::Hidden)
    }

    /// True if this style uses multiple parallel strands (double / triple / 3D bevel).
    #[inline]
    pub const fn is_multi_strand(self) -> bool {
        matches!(
            self,
            Self::Double
                | Self::SlimThick
                | Self::ThickSlim
                | Self::SlimThickSlim
                | Self::DoubleWave
                | Self::Ridge
                | Self::Outset
                | Self::Groove
                | Self::Inset
        )
    }

    /// Convert from model [`ModelBorderStyle`] (`0..=17`).
    #[inline]
    pub const fn from_model(style: ModelBorderStyle) -> Self {
        match style {
            ModelBorderStyle::None => Self::None,
            ModelBorderStyle::Solid => Self::Solid,
            ModelBorderStyle::Dash => Self::Dashed,
            ModelBorderStyle::Dot => Self::Dotted,
            ModelBorderStyle::DashDot => Self::DashDot,
            ModelBorderStyle::DashDotDot => Self::DashDotDot,
            ModelBorderStyle::LongDash => Self::LongDash,
            ModelBorderStyle::CircleDot => Self::CircleDot,
            ModelBorderStyle::DoubleSlim => Self::Double,
            ModelBorderStyle::SlimThick => Self::SlimThick,
            ModelBorderStyle::ThickSlim => Self::ThickSlim,
            ModelBorderStyle::SlimThickSlim => Self::SlimThickSlim,
            ModelBorderStyle::Wave => Self::Wave,
            ModelBorderStyle::DoubleWave => Self::DoubleWave,
            ModelBorderStyle::Thick3D => Self::Ridge,
            ModelBorderStyle::Thick3DReverse => Self::Groove,
            ModelBorderStyle::Slim3D => Self::Outset,
            ModelBorderStyle::Slim3DReverse => Self::Inset,
        }
    }

    /// Convert to Paint IR v2 [`PaintBorderStyle`].
    #[inline]
    pub const fn to_paint_style(self) -> PaintBorderStyle {
        match self {
            Self::None | Self::Hidden => PaintBorderStyle::None,
            Self::Solid => PaintBorderStyle::Solid,
            Self::Dashed => PaintBorderStyle::Dash,
            Self::Dotted => PaintBorderStyle::Dot,
            Self::DashDot => PaintBorderStyle::DashDot,
            Self::DashDotDot => PaintBorderStyle::DashDotDot,
            Self::LongDash => PaintBorderStyle::LongDash,
            Self::CircleDot => PaintBorderStyle::CircleDot,
            Self::Double => PaintBorderStyle::DoubleSlim,
            Self::SlimThick => PaintBorderStyle::SlimThick,
            Self::ThickSlim => PaintBorderStyle::ThickSlim,
            Self::SlimThickSlim => PaintBorderStyle::SlimThickSlim,
            Self::Wave => PaintBorderStyle::Wave,
            Self::DoubleWave => PaintBorderStyle::DoubleWave,
            Self::Ridge => PaintBorderStyle::Thick3D,
            Self::Groove => PaintBorderStyle::Thick3DReverse,
            Self::Outset => PaintBorderStyle::Slim3D,
            Self::Inset => PaintBorderStyle::Slim3DReverse,
        }
    }

    /// Convert to model [`ModelBorderStyle`].
    #[inline]
    pub const fn to_model_style(self) -> ModelBorderStyle {
        match self {
            Self::None | Self::Hidden => ModelBorderStyle::None,
            Self::Solid => ModelBorderStyle::Solid,
            Self::Dashed => ModelBorderStyle::Dash,
            Self::Dotted => ModelBorderStyle::Dot,
            Self::DashDot => ModelBorderStyle::DashDot,
            Self::DashDotDot => ModelBorderStyle::DashDotDot,
            Self::LongDash => ModelBorderStyle::LongDash,
            Self::CircleDot => ModelBorderStyle::CircleDot,
            Self::Double => ModelBorderStyle::DoubleSlim,
            Self::SlimThick => ModelBorderStyle::SlimThick,
            Self::ThickSlim => ModelBorderStyle::ThickSlim,
            Self::SlimThickSlim => ModelBorderStyle::SlimThickSlim,
            Self::Wave => ModelBorderStyle::Wave,
            Self::DoubleWave => ModelBorderStyle::DoubleWave,
            Self::Ridge => ModelBorderStyle::Thick3D,
            Self::Groove => ModelBorderStyle::Thick3DReverse,
            Self::Outset => ModelBorderStyle::Slim3D,
            Self::Inset => ModelBorderStyle::Slim3DReverse,
        }
    }

    /// Mirror asymmetric styles (`SlimThick <-> ThickSlim`, `Ridge <-> Groove`, `Outset <-> Inset`).
    #[inline]
    pub const fn flip_asymmetric(self) -> Self {
        match self {
            Self::SlimThick => Self::ThickSlim,
            Self::ThickSlim => Self::SlimThick,
            Self::Ridge => Self::Groove,
            Self::Groove => Self::Ridge,
            Self::Outset => Self::Inset,
            Self::Inset => Self::Outset,
            other => other,
        }
    }
}

/// Element specificity hierarchy for border-collapse conflict resolution:
/// `Cell > Row > RowGroup > Column > ColumnGroup > Table`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BorderOriginLevel {
    #[default]
    Cell = 6,
    Row = 5,
    RowGroup = 4,
    Column = 3,
    ColumnGroup = 2,
    Table = 1,
}

impl BorderOriginLevel {
    /// Higher numeric rank beats lower rank (`Cell = 6` down to `Table = 1`).
    #[inline]
    pub const fn rank(self) -> u8 {
        self as u8
    }
}

/// Logical side of a cell or table box contributing a border candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeSide {
    Top,
    Right,
    Bottom,
    Left,
}

/// Deterministic reading-order tie-breaker key for a border candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadingOrderKey {
    pub row: usize,
    pub col: usize,
    /// Secondary tie-breaker within identical `(row, col)` (0 = top/start edge, 1 = bottom/end edge).
    pub sub_order: u8,
}

impl ReadingOrderKey {
    pub const fn new(row: usize, col: usize, sub_order: u8) -> Self {
        Self {
            row,
            col,
            sub_order,
        }
    }

    /// Compare reading order: returns `Ordering::Greater` when `self` precedes `other` in
    /// reading order (and therefore WINS ties under CSS 2.1 §17.6.2.1 rule 4).
    ///
    /// - LTR: smaller `row` wins, then smaller `col` wins, then smaller `sub_order` wins.
    /// - RTL: smaller `row` wins, then **larger** `col` wins (right-to-left reading start), then smaller `sub_order` wins.
    pub const fn compare_precedence(self, other: Self, rtl: bool) -> Ordering {
        if self.row != other.row {
            return if self.row < other.row {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        if self.col != other.col {
            let self_wins = if rtl {
                self.col > other.col
            } else {
                self.col < other.col
            };
            return if self_wins {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        if self.sub_order != other.sub_order {
            return if self.sub_order < other.sub_order {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        Ordering::Equal
    }
}

/// Which of the 6 precedence tiers decided the winning border on a shared edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WinningTier {
    /// Tier 1: A `Hidden` candidate suppressed the entire edge.
    HiddenSuppression,
    /// Tier 2: Visible border beat `None` / zero-width candidates.
    VisibleOverNone,
    /// Tier 3: Higher style priority won (`Double > Solid > Dashed > Dotted > Ridge > Outset > Groove > Inset`).
    StylePriority,
    /// Tier 4: Wider border won.
    Width,
    /// Tier 5: More specific element origin won (`Cell > Row > RowGroup > Column > ColumnGroup > Table`).
    ElementOrigin,
    /// Tier 6: Earlier reading-order candidate won (LTR top/left, RTL top/right).
    ReadingOrder,
    /// Exact tie resolved by darker color / deterministic order.
    ExactTieFallback,
    /// No visible candidate existed on this edge.
    #[default]
    EmptyEdge,
}

/// Precedence policy governing Tier 3 vs Tier 4 ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictPrecedenceMode {
    /// Strict 6-tier precedence:
    /// `Hidden > VisibleOverNone > StylePriority > Width > ElementOrigin > ReadingOrder`.
    #[default]
    StrictSixTier,
    /// Classic CSS 2.1 §17.6.2.1 ordering where `Width` precedes `StylePriority`:
    /// `Hidden > VisibleOverNone > Width > StylePriority > ElementOrigin > ReadingOrder`.
    Css21WidthFirst,
}

/// A single border declaration competing on a shared grid edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderCandidate {
    pub style: CollapseBorderStyle,
    pub width_hwp: HwpUnit,
    pub color: ColorRef,
    pub origin: BorderOriginLevel,
    pub reading_order: ReadingOrderKey,
    pub side: EdgeSide,
    pub cell_index: Option<usize>,
}

impl BorderCandidate {
    /// Construct a cell-level border candidate.
    pub fn cell(
        style: CollapseBorderStyle,
        width_hwp: HwpUnit,
        color: ColorRef,
        row: usize,
        col: usize,
        side: EdgeSide,
        cell_index: usize,
    ) -> Self {
        let sub = match side {
            EdgeSide::Top | EdgeSide::Left => 0,
            EdgeSide::Bottom | EdgeSide::Right => 1,
        };
        Self {
            style,
            width_hwp,
            color,
            origin: BorderOriginLevel::Cell,
            reading_order: ReadingOrderKey::new(row, col, sub),
            side,
            cell_index: Some(cell_index),
        }
    }

    /// Construct a candidate from a [`RichBorderEdge`] at a specified origin level.
    pub fn from_rich_edge(
        edge: RichBorderEdge,
        origin: BorderOriginLevel,
        row: usize,
        col: usize,
        side: EdgeSide,
        cell_index: Option<usize>,
    ) -> Self {
        let sub = match side {
            EdgeSide::Top | EdgeSide::Left => 0,
            EdgeSide::Bottom | EdgeSide::Right => 1,
        };
        Self {
            style: CollapseBorderStyle::from_model(edge.style),
            width_hwp: edge.width,
            color: edge.color,
            origin,
            reading_order: ReadingOrderKey::new(row, col, sub),
            side,
            cell_index,
        }
    }

    /// True if this candidate is effectively visible (`style.is_visible()` and `width_hwp > 0`).
    #[inline]
    pub const fn is_visible(&self) -> bool {
        self.style.is_visible() && self.width_hwp.raw() > 0
    }

    /// Perceived luminance (`0..=255000`, lower = darker) used only for exact-tie determinism.
    #[inline]
    const fn luma_key(&self) -> u32 {
        299 * (self.color.r as u32) + 587 * (self.color.g as u32) + 114 * (self.color.b as u32)
    }
}

/// Resolved winning border on a single grid edge segment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedBorderEdge {
    pub style: CollapseBorderStyle,
    pub width_hwp: HwpUnit,
    pub width_px: f64,
    pub color: ColorRef,
    pub winning_origin: BorderOriginLevel,
    pub winning_tier: WinningTier,
    pub candidate_count: usize,
    pub is_hidden: bool,
    pub is_internal_merged: bool,
}

impl Default for ResolvedBorderEdge {
    fn default() -> Self {
        Self::empty()
    }
}

impl ResolvedBorderEdge {
    /// Construct an empty non-visible edge.
    pub const fn empty() -> Self {
        Self {
            style: CollapseBorderStyle::None,
            width_hwp: HwpUnit::ZERO,
            width_px: 0.0,
            color: ColorRef::BLACK,
            winning_origin: BorderOriginLevel::Table,
            winning_tier: WinningTier::EmptyEdge,
            candidate_count: 0,
            is_hidden: false,
            is_internal_merged: false,
        }
    }

    /// Construct a suppressed internal edge inside a merged `col_span`/`row_span` cell.
    pub const fn internal_merged() -> Self {
        Self {
            is_internal_merged: true,
            ..Self::empty()
        }
    }

    /// Construct a `Hidden`-suppressed edge.
    pub const fn hidden_suppressed(origin: BorderOriginLevel, candidate_count: usize) -> Self {
        Self {
            style: CollapseBorderStyle::Hidden,
            width_hwp: HwpUnit::ZERO,
            width_px: 0.0,
            color: ColorRef::BLACK,
            winning_origin: origin,
            winning_tier: WinningTier::HiddenSuppression,
            candidate_count,
            is_hidden: true,
            is_internal_merged: false,
        }
    }

    /// True if this resolved edge draws visible ink.
    #[inline]
    pub fn is_visible(&self) -> bool {
        !self.is_hidden
            && !self.is_internal_merged
            && self.style.is_visible()
            && self.width_px > GEOM_EPS
    }

    /// Convert to [`RichBorderEdge`].
    pub const fn to_rich_edge(&self) -> RichBorderEdge {
        RichBorderEdge {
            style: self.style.to_model_style(),
            width: self.width_hwp,
            color: self.color,
        }
    }
}

/// Pairwise comparison of two visible [`BorderCandidate`]s returning `(Ordering, WinningTier)`.
///
/// `Ordering::Greater` means `a` strictly beats `b`.
pub fn compare_visible_candidates(
    a: &BorderCandidate,
    b: &BorderCandidate,
    mode: ConflictPrecedenceMode,
    rtl: bool,
) -> (Ordering, WinningTier) {
    let style_cmp = a
        .style
        .style_priority_rank()
        .cmp(&b.style.style_priority_rank());
    let width_cmp = a.width_hwp.raw().cmp(&b.width_hwp.raw());

    match mode {
        ConflictPrecedenceMode::StrictSixTier => {
            if style_cmp != Ordering::Equal {
                return (style_cmp, WinningTier::StylePriority);
            }
            if width_cmp != Ordering::Equal {
                return (width_cmp, WinningTier::Width);
            }
        }
        ConflictPrecedenceMode::Css21WidthFirst => {
            if width_cmp != Ordering::Equal {
                return (width_cmp, WinningTier::Width);
            }
            if style_cmp != Ordering::Equal {
                return (style_cmp, WinningTier::StylePriority);
            }
        }
    }

    let origin_cmp = a.origin.rank().cmp(&b.origin.rank());
    if origin_cmp != Ordering::Equal {
        return (origin_cmp, WinningTier::ElementOrigin);
    }

    let order_cmp = a.reading_order.compare_precedence(b.reading_order, rtl);
    if order_cmp != Ordering::Equal {
        return (order_cmp, WinningTier::ReadingOrder);
    }

    // Exact tie fallback: darker color wins for visual determinism.
    let luma_cmp = b.luma_key().cmp(&a.luma_key());
    (luma_cmp, WinningTier::ExactTieFallback)
}

/// Resolve an arbitrary slice of competing [`BorderCandidate`]s on a single shared table edge
/// using the exact 6-tier border-collapse conflict matrix!
pub fn resolve_border_conflict(
    candidates: &[BorderCandidate],
    mode: ConflictPrecedenceMode,
    rtl: bool,
) -> ResolvedBorderEdge {
    let count = candidates.len();
    if count == 0 {
        return ResolvedBorderEdge::empty();
    }

    // Tier 1: Any `Hidden` border immediately suppresses the entire edge!
    if let Some(hidden) = candidates
        .iter()
        .filter(|c| c.style == CollapseBorderStyle::Hidden)
        .max_by_key(|c| c.origin.rank())
    {
        return ResolvedBorderEdge::hidden_suppressed(hidden.origin, count);
    }

    // Tier 2: Eliminate `None` / zero-width candidates.
    let visible: Vec<&BorderCandidate> = candidates.iter().filter(|c| c.is_visible()).collect();
    if visible.is_empty() {
        return ResolvedBorderEdge {
            candidate_count: count,
            ..ResolvedBorderEdge::empty()
        };
    }

    if visible.len() == 1 {
        let win = visible[0];
        return ResolvedBorderEdge {
            style: win.style,
            width_hwp: win.width_hwp,
            width_px: hwp_unit_to_px(win.width_hwp).max(0.0),
            color: win.color,
            winning_origin: win.origin,
            winning_tier: WinningTier::VisibleOverNone,
            candidate_count: count,
            is_hidden: false,
            is_internal_merged: false,
        };
    }

    // Tiers 3..6: Tournament selection tracking the deciding tier against the runner-up.
    let mut best = visible[0];
    let mut best_tier = WinningTier::ExactTieFallback;

    for &cand in &visible[1..] {
        let (ord, tier) = compare_visible_candidates(cand, best, mode, rtl);
        match ord {
            Ordering::Greater => {
                best = cand;
                best_tier = tier;
            }
            Ordering::Less | Ordering::Equal => {
                // Keep track of the tightest tier that separated best from any runner-up.
                if tier_specificity(tier) > tier_specificity(best_tier)
                    || best_tier == WinningTier::ExactTieFallback
                {
                    best_tier = tier;
                }
            }
        }
    }

    // Recompute exact deciding tier against the strongest distinct runner-up so the diagnostic
    // tier accurately reflects why `best` beat its closest competitor!
    let mut runner_up: Option<&BorderCandidate> = None;
    for &cand in &visible {
        if std::ptr::eq(cand, best) {
            continue;
        }
        runner_up = match runner_up {
            None => Some(cand),
            Some(prev) => {
                let (ord, _) = compare_visible_candidates(cand, prev, mode, rtl);
                if ord == Ordering::Greater {
                    Some(cand)
                } else {
                    Some(prev)
                }
            }
        };
    }
    if let Some(ru) = runner_up {
        let (_, deciding_tier) = compare_visible_candidates(best, ru, mode, rtl);
        best_tier = deciding_tier;
    }

    ResolvedBorderEdge {
        style: best.style,
        width_hwp: best.width_hwp,
        width_px: hwp_unit_to_px(best.width_hwp).max(0.0),
        color: best.color,
        winning_origin: best.origin,
        winning_tier: best_tier,
        candidate_count: count,
        is_hidden: false,
        is_internal_merged: false,
    }
}

const fn tier_specificity(t: WinningTier) -> u8 {
    match t {
        WinningTier::EmptyEdge => 0,
        WinningTier::HiddenSuppression => 1,
        WinningTier::VisibleOverNone => 2,
        WinningTier::StylePriority => 3,
        WinningTier::Width => 4,
        WinningTier::ElementOrigin => 5,
        WinningTier::ReadingOrder => 6,
        WinningTier::ExactTieFallback => 7,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4-Way Corner Junction & Miter / Bevel / Notch Polygon Solver
// ─────────────────────────────────────────────────────────────────────────────

/// Corner join geometry mode at grid intersections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CornerJoinStyle {
    /// Exact diagonal miter polygon split between adjacent incident arms of differing widths/colors.
    #[default]
    Miter,
    /// Chamfered bevel cut on outer corners (or automatically triggered when miter ratio exceeds limit).
    Bevel,
    /// Stepped/notched join: dominant arm runs straight through while weaker arms butt flush.
    Notch,
}

/// Topological classification of a 4-way grid vertex `(row_vertex, col_vertex)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JunctionTopology {
    Empty,
    DeadEnd,
    StraightHorizontal,
    StraightVertical,
    CornerL,
    Tee,
    Cross4Way,
}

/// Cardinal incident arm index around a grid vertex (`[North, East, South, West]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JunctionArm {
    North = 0,
    East = 1,
    South = 2,
    West = 3,
}

impl JunctionArm {
    pub const ALL: [Self; 4] = [Self::North, Self::East, Self::South, Self::West];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Closed polygon fragment filling one arm's wedge inside a 4-way border corner junction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CornerJunctionPolygon {
    pub arm: JunctionArm,
    pub vertices: Vec<(f64, f64)>,
    pub color: PaintColor,
    pub width_px: f64,
    pub style: CollapseBorderStyle,
    pub area: f64,
}

impl CornerJunctionPolygon {
    /// Convert this polygon into a closed [`VectorPath`].
    pub fn to_vector_path(&self) -> VectorPath {
        VectorPath::from_polygon(&self.vertices, true)
    }

    /// Emit a [`PaintCommand::FillPath`] for this corner wedge.
    pub fn to_paint_command(&self, origin_x: f64, origin_y: f64) -> PaintCommand {
        let shifted: Vec<(f64, f64)> = self
            .vertices
            .iter()
            .map(|&(px, py)| (origin_x + px, origin_y + py))
            .collect();
        PaintCommand::FillPath {
            path: VectorPath::from_polygon(&shifted, true),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(self.color),
        }
    }
}

/// Complete resolved corner junction at grid vertex `(row_vertex, col_vertex)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CornerJunctionSolution {
    pub row_vertex: usize,
    pub col_vertex: usize,
    pub x: f64,
    pub y: f64,
    pub topology: JunctionTopology,
    pub join_style: CornerJoinStyle,
    /// Full stroke widths `[N, E, S, W]` in pixels (`0.0` if absent/hidden).
    pub arm_widths: [f64; 4],
    /// Distance each arm's main segment should stop short of `(x, y)` so the junction polygons
    /// bridge seamlessly without overdraw `[N, E, S, W]`.
    pub arm_trims: [f64; 4],
    /// Exact non-overlapping corner polygons filling the junction hub.
    pub polygons: Vec<CornerJunctionPolygon>,
    /// Axis-aligned bounding box of the junction hub.
    pub bounds: RectPx,
}

/// Compute unsigned polygon area via the Shoelace formula.
pub fn polygon_area(pts: &[(f64, f64)]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for (i, &(x0, y0)) in pts.iter().enumerate() {
        let (x1, y1) = pts[(i + 1) % pts.len()];
        sum += x0 * y1 - x1 * y0;
    }
    0.5 * sum.abs()
}

/// Remove consecutive duplicate vertices within `GEOM_EPS` (including wrap-around).
fn clean_polygon_vertices(raw: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(raw.len());
    for pt in raw {
        if let Some(&last) = out.last()
            && (pt.0 - last.0).abs() <= GEOM_EPS
            && (pt.1 - last.1).abs() <= GEOM_EPS
        {
            continue;
        }
        out.push(pt);
    }
    while out.len() > 1 {
        let first = out[0];
        let last = out[out.len() - 1];
        if (first.0 - last.0).abs() <= GEOM_EPS && (first.1 - last.1).abs() <= GEOM_EPS {
            out.pop();
        } else {
            break;
        }
    }
    out
}

/// Classify junction topology from visibility booleans `[north, east, south, west]`.
pub const fn classify_junction_topology(vis: [bool; 4]) -> JunctionTopology {
    let [n, e, s, w] = vis;
    let count = (n as u8) + (e as u8) + (s as u8) + (w as u8);
    match count {
        0 => JunctionTopology::Empty,
        1 => JunctionTopology::DeadEnd,
        2 => {
            if (n && s) && !e && !w {
                JunctionTopology::StraightVertical
            } else if (e && w) && !n && !s {
                JunctionTopology::StraightHorizontal
            } else {
                JunctionTopology::CornerL
            }
        }
        3 => JunctionTopology::Tee,
        _ => JunctionTopology::Cross4Way,
    }
}

/// Precedence score for an arm in `Notch` mode (wider + higher style rank wins straight-through).
fn arm_dominance_key(edge: &ResolvedBorderEdge) -> (u8, i32, u8) {
    if !edge.is_visible() {
        return (0, 0, 0);
    }
    (
        edge.style.style_priority_rank(),
        edge.width_hwp.raw(),
        edge.winning_origin.rank(),
    )
}

/// Solve exact 4-way corner junction geometry (`Miter`, `Bevel`, or `Notch`) for 4 incident
/// borders `[North, East, South, West]` meeting at `(x, y)`.
///
/// Guarantees:
/// - Handles arbitrary differing widths (`w_N != w_E != w_S != w_W`) and differing colors.
/// - Every emitted polygon is non-degenerate (`area > 0`) and cleanly bounded within the hub box.
/// - `arm_trims` specify the exact setback from `(x, y)` for each incident line segment so
///   stroking the trimmed line + filling `polygons` yields zero hairline gaps and zero overdraw!
pub fn solve_4way_corner_junction(
    row_vertex: usize,
    col_vertex: usize,
    x: f64,
    y: f64,
    arms: [Option<ResolvedBorderEdge>; 4],
    join_style: CornerJoinStyle,
    miter_limit: f64,
) -> CornerJunctionSolution {
    let resolved: [ResolvedBorderEdge; 4] = [
        arms[0].unwrap_or_default(),
        arms[1].unwrap_or_default(),
        arms[2].unwrap_or_default(),
        arms[3].unwrap_or_default(),
    ];
    let vis = [
        resolved[0].is_visible(),
        resolved[1].is_visible(),
        resolved[2].is_visible(),
        resolved[3].is_visible(),
    ];
    let widths = [
        if vis[0] { resolved[0].width_px } else { 0.0 },
        if vis[1] { resolved[1].width_px } else { 0.0 },
        if vis[2] { resolved[2].width_px } else { 0.0 },
        if vis[3] { resolved[3].width_px } else { 0.0 },
    ];
    let half = [
        widths[0] * 0.5,
        widths[1] * 0.5,
        widths[2] * 0.5,
        widths[3] * 0.5,
    ];
    let topology = classify_junction_topology(vis);

    // Hub extents around (x, y) in cardinal directions:
    // North/South widths expand horizontally; East/West widths expand vertically.
    let left_ext = half[0].max(half[2]);
    let right_ext = half[0].max(half[2]);
    let top_ext = half[1].max(half[3]);
    let bot_ext = half[1].max(half[3]);

    let bounds = RectPx {
        x: x - left_ext,
        y: y - top_ext,
        width: left_ext + right_ext,
        height: top_ext + bot_ext,
    };

    let make_poly =
        |arm: JunctionArm, raw_verts: Vec<(f64, f64)>| -> Option<CornerJunctionPolygon> {
            let edge = resolved[arm.index()];
            if !edge.is_visible() {
                return None;
            }
            let verts = clean_polygon_vertices(raw_verts);
            let area = polygon_area(&verts);
            if verts.len() < 3 || area <= GEOM_EPS * 10.0 {
                return None;
            }
            Some(CornerJunctionPolygon {
                arm,
                vertices: verts,
                color: PaintColor::from(edge.color),
                width_px: edge.width_px,
                style: edge.style,
                area,
            })
        };

    let mut polygons = Vec::new();
    let mut arm_trims = [0.0; 4];

    match topology {
        JunctionTopology::Empty
        | JunctionTopology::DeadEnd
        | JunctionTopology::StraightHorizontal
        | JunctionTopology::StraightVertical => {
            // No corner polygon needed; incident edges meet cleanly at (x, y) with zero trim.
        }
        JunctionTopology::CornerL => {
            // Exactly one vertical arm (N or S) and one horizontal arm (E or W).
            let v_arm = if vis[0] {
                JunctionArm::North
            } else {
                JunctionArm::South
            };
            let h_arm = if vis[1] {
                JunctionArm::East
            } else {
                JunctionArm::West
            };
            let hv = half[v_arm.index()]; // half-width of vertical arm (X extent)
            let hh = half[h_arm.index()]; // half-width of horizontal arm (Y extent)

            // Direction signs from (x, y) into the arm bodies:
            let v_dir = if v_arm == JunctionArm::North {
                -1.0
            } else {
                1.0
            };
            let h_dir = if h_arm == JunctionArm::East {
                1.0
            } else {
                -1.0
            };

            // Outer corner is opposite both arm directions; inner corner is along both arm directions.
            let outer_x = x - h_dir * hv;
            let outer_y = y - v_dir * hh;
            let inner_x = x + h_dir * hv;
            let inner_y = y + v_dir * hh;

            // Trim each arm back to the inner hub face so the corner polygons own the entire box.
            arm_trims[v_arm.index()] = hh;
            arm_trims[h_arm.index()] = hv;

            // Determine effective join style (auto-fallback to Bevel if width ratio exceeds miter_limit).
            let width_ratio = hv.max(hh) / hv.min(hh).max(GEOM_EPS);
            let eff_join = if join_style == CornerJoinStyle::Miter
                && miter_limit.is_finite()
                && miter_limit >= 1.0
                && width_ratio > miter_limit
            {
                CornerJoinStyle::Bevel
            } else {
                join_style
            };

            match eff_join {
                CornerJoinStyle::Miter => {
                    // Exact diagonal miter split from outer_corner to inner_corner:
                    // Horizontal arm wedge: outer -> (inner_x, outer_y) -> inner
                    if let Some(p) = make_poly(
                        h_arm,
                        vec![(outer_x, outer_y), (inner_x, outer_y), (inner_x, inner_y)],
                    ) {
                        polygons.push(p);
                    }
                    // Vertical arm wedge: outer -> inner -> (outer_x, inner_y)
                    if let Some(p) = make_poly(
                        v_arm,
                        vec![(outer_x, outer_y), (inner_x, inner_y), (outer_x, inner_y)],
                    ) {
                        polygons.push(p);
                    }
                }
                CornerJoinStyle::Bevel => {
                    // Chamfer off the sharp outer corner tip by cutting along the chord between
                    // the outer midpoints `(x, outer_y)` and `(outer_x, y)`.
                    let chamfer_h = (x, outer_y);
                    let chamfer_v = (outer_x, y);
                    // Horizontal arm quad: chamfer_h -> (inner_x, outer_y) -> inner -> (x, y)
                    if let Some(p) = make_poly(
                        h_arm,
                        vec![chamfer_h, (inner_x, outer_y), (inner_x, inner_y), (x, y)],
                    ) {
                        polygons.push(p);
                    }
                    // Vertical arm quad: chamfer_v -> (x, y) -> inner -> (outer_x, inner_y)
                    if let Some(p) = make_poly(
                        v_arm,
                        vec![chamfer_v, (x, y), (inner_x, inner_y), (outer_x, inner_y)],
                    ) {
                        polygons.push(p);
                    }
                    // Fill central chamfer triangle `(chamfer_h, (x, y), chamfer_v)` with the dominant arm's color.
                    let dom = if arm_dominance_key(&resolved[h_arm.index()])
                        >= arm_dominance_key(&resolved[v_arm.index()])
                    {
                        h_arm
                    } else {
                        v_arm
                    };
                    if let Some(p) = make_poly(dom, vec![chamfer_h, (x, y), chamfer_v]) {
                        polygons.push(p);
                    }
                }
                CornerJoinStyle::Notch => {
                    // Higher-precedence arm claims the entire corner box; weaker arm stops flush!
                    let h_wins = arm_dominance_key(&resolved[h_arm.index()])
                        >= arm_dominance_key(&resolved[v_arm.index()]);
                    let winner = if h_wins { h_arm } else { v_arm };
                    if let Some(p) = make_poly(
                        winner,
                        vec![
                            (outer_x, outer_y),
                            (inner_x, outer_y),
                            (inner_x, inner_y),
                            (outer_x, inner_y),
                        ],
                    ) {
                        polygons.push(p);
                    }
                }
            }
        }
        JunctionTopology::Tee | JunctionTopology::Cross4Way => {
            // General 3-way and 4-way intersection solver supporting arbitrary differing widths & colors!
            arm_trims = [
                if vis[0] { top_ext } else { 0.0 },
                if vis[1] { right_ext } else { 0.0 },
                if vis[2] { bot_ext } else { 0.0 },
                if vis[3] { left_ext } else { 0.0 },
            ];

            match join_style {
                CornerJoinStyle::Notch => {
                    // Dominant axis (horizontal vs vertical) passes completely through the hub;
                    // subordinate perpendicular arms butt cleanly against its outer face!
                    let horiz_dom =
                        arm_dominance_key(&resolved[1]).max(arm_dominance_key(&resolved[3]));
                    let vert_dom =
                        arm_dominance_key(&resolved[0]).max(arm_dominance_key(&resolved[2]));

                    if horiz_dom >= vert_dom {
                        // Horizontal bar(s) pass straight through `[x - left_ext, x + right_ext]`.
                        if vis[3] {
                            let y0 = y - half[3];
                            let y1 = y + half[3];
                            if let Some(p) = make_poly(
                                JunctionArm::West,
                                vec![(x - left_ext, y0), (x, y0), (x, y1), (x - left_ext, y1)],
                            ) {
                                polygons.push(p);
                            }
                        }
                        if vis[1] {
                            let y0 = y - half[1];
                            let y1 = y + half[1];
                            if let Some(p) = make_poly(
                                JunctionArm::East,
                                vec![(x, y0), (x + right_ext, y0), (x + right_ext, y1), (x, y1)],
                            ) {
                                polygons.push(p);
                            }
                        }
                        // Vertical stems only fill any remaining stub between horizontal bar face and hub edge.
                        if vis[0] && top_ext > half[1].min(half[3]) + GEOM_EPS {
                            let y_bar = y - half[1].max(half[3]);
                            let y_top = y - top_ext;
                            if y_bar > y_top + GEOM_EPS
                                && let Some(p) = make_poly(
                                    JunctionArm::North,
                                    vec![
                                        (x - half[0], y_top),
                                        (x + half[0], y_top),
                                        (x + half[0], y_bar),
                                        (x - half[0], y_bar),
                                    ],
                                )
                            {
                                polygons.push(p);
                            }
                        }
                        if vis[2] && bot_ext > half[1].min(half[3]) + GEOM_EPS {
                            let y_bar = y + half[1].max(half[3]);
                            let y_bot = y + bot_ext;
                            if y_bot > y_bar + GEOM_EPS
                                && let Some(p) = make_poly(
                                    JunctionArm::South,
                                    vec![
                                        (x - half[2], y_bar),
                                        (x + half[2], y_bar),
                                        (x + half[2], y_bot),
                                        (x - half[2], y_bot),
                                    ],
                                )
                            {
                                polygons.push(p);
                            }
                        }
                    } else {
                        // Vertical bar(s) pass straight through `[y - top_ext, y + bot_ext]`.
                        if vis[0] {
                            let x0 = x - half[0];
                            let x1 = x + half[0];
                            if let Some(p) = make_poly(
                                JunctionArm::North,
                                vec![(x0, y - top_ext), (x1, y - top_ext), (x1, y), (x0, y)],
                            ) {
                                polygons.push(p);
                            }
                        }
                        if vis[2] {
                            let x0 = x - half[2];
                            let x1 = x + half[2];
                            if let Some(p) = make_poly(
                                JunctionArm::South,
                                vec![(x0, y), (x1, y), (x1, y + bot_ext), (x0, y + bot_ext)],
                            ) {
                                polygons.push(p);
                            }
                        }
                        if vis[3] {
                            let x_bar = x - half[0].max(half[2]);
                            let x_left = x - left_ext;
                            if x_bar > x_left + GEOM_EPS
                                && let Some(p) = make_poly(
                                    JunctionArm::West,
                                    vec![
                                        (x_left, y - half[3]),
                                        (x_bar, y - half[3]),
                                        (x_bar, y + half[3]),
                                        (x_left, y + half[3]),
                                    ],
                                )
                            {
                                polygons.push(p);
                            }
                        }
                        if vis[1] {
                            let x_bar = x + half[0].max(half[2]);
                            let x_right = x + right_ext;
                            if x_right > x_bar + GEOM_EPS
                                && let Some(p) = make_poly(
                                    JunctionArm::East,
                                    vec![
                                        (x_bar, y - half[1]),
                                        (x_right, y - half[1]),
                                        (x_right, y + half[1]),
                                        (x_bar, y + half[1]),
                                    ],
                                )
                            {
                                polygons.push(p);
                            }
                        }
                    }
                }
                CornerJoinStyle::Miter | CornerJoinStyle::Bevel => {
                    // Exact 4-quadrant miter decomposition around hub center `(x, y)`!
                    // Inner quadrant intersection corners:
                    let ne = (x + half[0], y - half[1]);
                    let se = (x + half[2], y + half[1]);
                    let sw = (x - half[2], y + half[3]);
                    let nw = (x - half[0], y - half[3]);

                    // North arm polygon: meets NW and NE miter rays into (x, y).
                    if vis[0] {
                        let mut pts = vec![(x - half[0], y - top_ext), (x + half[0], y - top_ext)];
                        if vis[1] {
                            pts.push(ne);
                        } else {
                            pts.push((x + half[0], y + if vis[2] { 0.0 } else { bot_ext }));
                        }
                        pts.push((x, y));
                        if vis[3] {
                            pts.push(nw);
                        } else {
                            pts.push((x - half[0], y + if vis[2] { 0.0 } else { bot_ext }));
                        }
                        if let Some(p) = make_poly(JunctionArm::North, pts) {
                            polygons.push(p);
                        }
                    }

                    // East arm polygon: meets NE and SE miter rays into (x, y).
                    if vis[1] {
                        let mut pts =
                            vec![(x + right_ext, y - half[1]), (x + right_ext, y + half[1])];
                        if vis[2] {
                            pts.push(se);
                        } else {
                            pts.push((x - if vis[3] { 0.0 } else { left_ext }, y + half[1]));
                        }
                        pts.push((x, y));
                        if vis[0] {
                            pts.push(ne);
                        } else {
                            pts.push((x - if vis[3] { 0.0 } else { left_ext }, y - half[1]));
                        }
                        if let Some(p) = make_poly(JunctionArm::East, pts) {
                            polygons.push(p);
                        }
                    }

                    // South arm polygon: meets SE and SW miter rays into (x, y).
                    if vis[2] {
                        let mut pts = vec![(x + half[2], y + bot_ext), (x - half[2], y + bot_ext)];
                        if vis[3] {
                            pts.push(sw);
                        } else {
                            pts.push((x - half[2], y - if vis[0] { 0.0 } else { top_ext }));
                        }
                        pts.push((x, y));
                        if vis[1] {
                            pts.push(se);
                        } else {
                            pts.push((x + half[2], y - if vis[0] { 0.0 } else { top_ext }));
                        }
                        if let Some(p) = make_poly(JunctionArm::South, pts) {
                            polygons.push(p);
                        }
                    }

                    // West arm polygon: meets SW and NW miter rays into (x, y).
                    if vis[3] {
                        let mut pts =
                            vec![(x - left_ext, y + half[3]), (x - left_ext, y - half[3])];
                        if vis[0] {
                            pts.push(nw);
                        } else {
                            pts.push((x + if vis[1] { 0.0 } else { right_ext }, y - half[3]));
                        }
                        pts.push((x, y));
                        if vis[2] {
                            pts.push(sw);
                        } else {
                            pts.push((x + if vis[1] { 0.0 } else { right_ext }, y + half[3]));
                        }
                        if let Some(p) = make_poly(JunctionArm::West, pts) {
                            polygons.push(p);
                        }
                    }
                }
            }
        }
    }

    CornerJunctionSolution {
        row_vertex,
        col_vertex,
        x,
        y,
        topology,
        join_style,
        arm_widths: widths,
        arm_trims,
        polygons,
        bounds,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Diagonal-Border Clipping Engine (Liang-Barsky + Asymmetric Border Inset)
// ─────────────────────────────────────────────────────────────────────────────

/// Classification of an emitted diagonal segment inside a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagonalSegmentKind {
    SlashPrimary,
    SlashFan,
    BackslashPrimary,
    BackslashFan,
    CenterHorizontal,
    CenterVertical,
}

/// Diagonal border specification attached to a single cell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagonalClipSpec {
    pub cell_index: usize,
    pub slash: DiagonalSpec,
    pub backslash: DiagonalSpec,
    pub center_line: CenterLineKind,
    pub edge: RichBorderEdge,
    /// Optional extra safety inset (px) inside the collapsed border inner faces.
    pub extra_inset_px: f64,
    /// If true, wrap emitted diagonal stroke commands in `PushClip(inner_rect)` / `PopClip`.
    pub emit_clip_commands: bool,
}

impl DiagonalClipSpec {
    /// True if any diagonal or center line is active and visible.
    pub fn is_active(&self) -> bool {
        self.edge.style != ModelBorderStyle::None
            && self.edge.width.raw() > 0
            && (self.slash.is_active()
                || self.backslash.is_active()
                || self.center_line != CenterLineKind::None)
    }
}

/// Single analytically clipped diagonal line segment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClippedDiagonalSegment {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub was_clipped: bool,
    pub kind: DiagonalSegmentKind,
}

/// Result of clipping all diagonal/center lines of a single cell against its collapsed borders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClippedCellDiagonals {
    pub cell_index: usize,
    pub outer_rect: RectPx,
    pub inner_clip_rect: RectPx,
    pub segments: Vec<ClippedDiagonalSegment>,
}

/// Exact Liang-Barsky parametric clipping of segment `(x1, y1) -> (x2, y2)` against axis-aligned `rect`.
///
/// Returns `Some((cx1, cy1, cx2, cy2, was_clipped))` or `None` if completely outside `rect`.
pub fn liang_barsky_clip_segment(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    rect: RectPx,
) -> Option<(f64, f64, f64, f64, bool)> {
    if rect.width <= GEOM_EPS || rect.height <= GEOM_EPS {
        return None;
    }
    let xmin = rect.x;
    let xmax = rect.x + rect.width;
    let ymin = rect.y;
    let ymax = rect.y + rect.height;

    let dx = x2 - x1;
    let dy = y2 - y1;

    let p = [-dx, dx, -dy, dy];
    let q = [x1 - xmin, xmax - x1, y1 - ymin, ymax - y1];

    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;

    for (&pi, &qi) in p.iter().zip(q.iter()) {
        if pi.abs() <= 1e-12 {
            if qi < -GEOM_EPS {
                return None;
            }
        } else {
            let r = qi / pi;
            if pi < 0.0 {
                if r > t1 + GEOM_EPS {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 - GEOM_EPS {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }

    if t0 > t1 + GEOM_EPS {
        return None;
    }
    let t0 = t0.clamp(0.0, 1.0);
    let t1 = t1.clamp(0.0, 1.0);
    let cx1 = x1 + t0 * dx;
    let cy1 = y1 + t0 * dy;
    let cx2 = x1 + t1 * dx;
    let cy2 = y1 + t1 * dy;
    if (cx2 - cx1).hypot(cy2 - cy1) <= GEOM_EPS {
        return None;
    }
    let was_clipped = t0 > GEOM_EPS || t1 < 1.0 - GEOM_EPS;
    Some((cx1, cy1, cx2, cy2, was_clipped))
}

/// Compute the inner clip rectangle of a cell after subtracting half the collapsed border widths
/// on each of its 4 sides `[top, right, bottom, left]` plus optional `extra_inset_px`.
pub fn compute_inner_border_clip_rect(
    outer_rect: RectPx,
    top_border_px: f64,
    right_border_px: f64,
    bottom_border_px: f64,
    left_border_px: f64,
    extra_inset_px: f64,
) -> RectPx {
    let inset = extra_inset_px.max(0.0);
    let l = left_border_px.max(0.0) * 0.5 + inset;
    let r = right_border_px.max(0.0) * 0.5 + inset;
    let t = top_border_px.max(0.0) * 0.5 + inset;
    let b = bottom_border_px.max(0.0) * 0.5 + inset;

    let x = outer_rect.x + l;
    let y = outer_rect.y + t;
    let w = (outer_rect.width - l - r).max(0.0);
    let h = (outer_rect.height - t - b).max(0.0);
    RectPx {
        x,
        y,
        width: w,
        height: h,
    }
}

/// Generate and analytically clip all diagonal (`slash`, `backslash`) and center lines for a cell
/// against its exact asymmetric collapsed border inner box.
pub fn clip_cell_diagonals(
    outer_rect: RectPx,
    side_border_widths_px: [f64; 4], // [top, right, bottom, left]
    spec: &DiagonalClipSpec,
) -> ClippedCellDiagonals {
    let inner_clip_rect = compute_inner_border_clip_rect(
        outer_rect,
        side_border_widths_px[0],
        side_border_widths_px[1],
        side_border_widths_px[2],
        side_border_widths_px[3],
        spec.extra_inset_px,
    );
    let mut segments = Vec::new();
    if !spec.is_active() || inner_clip_rect.width <= GEOM_EPS || inner_clip_rect.height <= GEOM_EPS
    {
        return ClippedCellDiagonals {
            cell_index: spec.cell_index,
            outer_rect,
            inner_clip_rect,
            segments,
        };
    }

    let x0 = outer_rect.x;
    let y0 = outer_rect.y;
    let x1 = outer_rect.x + outer_rect.width;
    let y1 = outer_rect.y + outer_rect.height;
    let xm = x0 + outer_rect.width * 0.5;
    let ym = y0 + outer_rect.height * 0.5;

    let mut push_clipped = |ax: f64, ay: f64, bx: f64, by: f64, kind: DiagonalSegmentKind| {
        if let Some((cx1, cy1, cx2, cy2, was_clipped)) =
            liang_barsky_clip_segment(ax, ay, bx, by, inner_clip_rect)
        {
            segments.push(ClippedDiagonalSegment {
                x1: cx1,
                y1: cy1,
                x2: cx2,
                y2: cy2,
                was_clipped,
                kind,
            });
        }
    };

    // 1. Slash diagonal (`/` = bottom-left <-> top-right).
    if spec.slash.is_active() {
        let (ox, oy, opp_x, opp_y) = if spec.slash.is_counter {
            (x0, y1, x1, y0)
        } else {
            (x1, y0, x0, y1)
        };
        match spec.slash.shape {
            DiagonalShape::None => {}
            DiagonalShape::CenterLine => {
                push_clipped(x0, ym, x1, ym, DiagonalSegmentKind::CenterHorizontal);
            }
            DiagonalShape::Slash => {
                if spec.slash.crooked {
                    push_clipped(ox, oy, xm, ym, DiagonalSegmentKind::SlashPrimary);
                    push_clipped(xm, ym, opp_x, opp_y, DiagonalSegmentKind::SlashPrimary);
                } else {
                    push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::SlashPrimary);
                }
            }
            DiagonalShape::LeftTopToBottomEdge => {
                push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::SlashPrimary);
                push_clipped(ox, oy, xm, opp_y, DiagonalSegmentKind::SlashFan);
            }
            DiagonalShape::LeftTopToRightEdge => {
                push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::SlashPrimary);
                push_clipped(ox, oy, opp_x, ym, DiagonalSegmentKind::SlashFan);
            }
            DiagonalShape::LeftTopToBothEdges => {
                push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::SlashPrimary);
                push_clipped(ox, oy, xm, opp_y, DiagonalSegmentKind::SlashFan);
                push_clipped(ox, oy, opp_x, ym, DiagonalSegmentKind::SlashFan);
            }
        }
    }

    // 2. Backslash diagonal (`\` = top-left <-> bottom-right).
    if spec.backslash.is_active() {
        let (ox, oy, opp_x, opp_y) = if spec.backslash.is_counter {
            (x1, y1, x0, y0)
        } else {
            (x0, y0, x1, y1)
        };
        match spec.backslash.shape {
            DiagonalShape::None => {}
            DiagonalShape::CenterLine => {
                push_clipped(xm, y0, xm, y1, DiagonalSegmentKind::CenterVertical);
            }
            DiagonalShape::Slash => {
                if spec.backslash.crooked {
                    push_clipped(ox, oy, xm, ym, DiagonalSegmentKind::BackslashPrimary);
                    push_clipped(xm, ym, opp_x, opp_y, DiagonalSegmentKind::BackslashPrimary);
                } else {
                    push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::BackslashPrimary);
                }
            }
            DiagonalShape::LeftTopToBottomEdge => {
                push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::BackslashPrimary);
                push_clipped(ox, oy, xm, opp_y, DiagonalSegmentKind::BackslashFan);
            }
            DiagonalShape::LeftTopToRightEdge => {
                push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::BackslashPrimary);
                push_clipped(ox, oy, opp_x, ym, DiagonalSegmentKind::BackslashFan);
            }
            DiagonalShape::LeftTopToBothEdges => {
                push_clipped(ox, oy, opp_x, opp_y, DiagonalSegmentKind::BackslashPrimary);
                push_clipped(ox, oy, xm, opp_y, DiagonalSegmentKind::BackslashFan);
                push_clipped(ox, oy, opp_x, ym, DiagonalSegmentKind::BackslashFan);
            }
        }
    }

    // 3. Explicit center lines.
    match spec.center_line {
        CenterLineKind::None => {}
        CenterLineKind::Horizontal => {
            push_clipped(x0, ym, x1, ym, DiagonalSegmentKind::CenterHorizontal);
        }
        CenterLineKind::Vertical => {
            push_clipped(xm, y0, xm, y1, DiagonalSegmentKind::CenterVertical);
        }
        CenterLineKind::Cross => {
            push_clipped(x0, ym, x1, ym, DiagonalSegmentKind::CenterHorizontal);
            push_clipped(xm, y0, xm, y1, DiagonalSegmentKind::CenterVertical);
        }
    }

    ClippedCellDiagonals {
        cell_index: spec.cell_index,
        outer_rect,
        inner_clip_rect,
        segments,
    }
}

/// Emit Paint IR v2 commands for a [`ClippedCellDiagonals`] result.
pub fn emit_clipped_diagonal_commands(
    clipped: &ClippedCellDiagonals,
    edge: RichBorderEdge,
    emit_clip: bool,
    origin_x: f64,
    origin_y: f64,
    out: &mut Vec<PaintCommand>,
) {
    if clipped.segments.is_empty() || edge.style == ModelBorderStyle::None {
        return;
    }
    let width_px = hwp_unit_to_px(edge.width).max(0.0);
    if width_px <= GEOM_EPS {
        return;
    }
    let paint_style = CollapseBorderStyle::from_model(edge.style).to_paint_style();
    let paint_color = PaintColor::from(edge.color);

    if emit_clip {
        out.push(PaintCommand::PushClip {
            shape: ClipShape::Rect(RectPx {
                x: origin_x + clipped.inner_clip_rect.x,
                y: origin_y + clipped.inner_clip_rect.y,
                width: clipped.inner_clip_rect.width,
                height: clipped.inner_clip_rect.height,
            }),
        });
    }

    for seg in &clipped.segments {
        let plan = paint_style.resolve_stroke_plan(
            origin_x + seg.x1,
            origin_y + seg.y1,
            origin_x + seg.x2,
            origin_y + seg.y2,
            width_px,
            paint_color,
        );
        for stroke in plan.strokes {
            match stroke.geometry {
                StrokeGeometry::Line { x1, y1, x2, y2 } => {
                    out.push(PaintCommand::StrokeLine {
                        x1,
                        y1,
                        x2,
                        y2,
                        stroke: stroke.style,
                        color: stroke.color,
                        border_style: plan.border_style,
                    });
                }
                StrokeGeometry::Path(path) => {
                    out.push(PaintCommand::StrokePath {
                        path,
                        stroke: stroke.style,
                        color: stroke.color,
                    });
                }
            }
        }
    }

    if emit_clip {
        out.push(PaintCommand::PopClip);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Full 2D Grid Border-Collapse Matrix Orchestrator
// ─────────────────────────────────────────────────────────────────────────────

/// Four-sided border declaration for a cell, row, row-group, column, col-group, or table box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FourSideBorderSpec {
    pub top: Option<(CollapseBorderStyle, HwpUnit, ColorRef)>,
    pub right: Option<(CollapseBorderStyle, HwpUnit, ColorRef)>,
    pub bottom: Option<(CollapseBorderStyle, HwpUnit, ColorRef)>,
    pub left: Option<(CollapseBorderStyle, HwpUnit, ColorRef)>,
}

impl FourSideBorderSpec {
    /// Uniform four-sided border.
    pub const fn uniform(style: CollapseBorderStyle, width_hwp: HwpUnit, color: ColorRef) -> Self {
        let e = Some((style, width_hwp, color));
        Self {
            top: e,
            right: e,
            bottom: e,
            left: e,
        }
    }

    /// Construct from four [`RichBorderEdge`]s.
    pub const fn from_rich_edges(
        top: RichBorderEdge,
        right: RichBorderEdge,
        bottom: RichBorderEdge,
        left: RichBorderEdge,
    ) -> Self {
        Self {
            top: Some((
                CollapseBorderStyle::from_model(top.style),
                top.width,
                top.color,
            )),
            right: Some((
                CollapseBorderStyle::from_model(right.style),
                right.width,
                right.color,
            )),
            bottom: Some((
                CollapseBorderStyle::from_model(bottom.style),
                bottom.width,
                bottom.color,
            )),
            left: Some((
                CollapseBorderStyle::from_model(left.style),
                left.width,
                left.color,
            )),
        }
    }

    /// Lookup side declaration.
    #[inline]
    pub const fn side(self, side: EdgeSide) -> Option<(CollapseBorderStyle, HwpUnit, ColorRef)> {
        match side {
            EdgeSide::Top => self.top,
            EdgeSide::Right => self.right,
            EdgeSide::Bottom => self.bottom,
            EdgeSide::Left => self.left,
        }
    }
}

/// Cell placement and border declaration fed into [`BorderCollapseInput`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderCellSpec {
    pub cell_index: usize,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub borders: FourSideBorderSpec,
    pub diagonal: Option<DiagonalClipSpec>,
}

/// Row-group or column-group range border declaration (`start..end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupBorderSpec {
    pub start: usize,
    pub end: usize,
    pub borders: FourSideBorderSpec,
}

/// Complete input bundle for solving a table's collapsed border matrix and corner junctions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderCollapseInput {
    pub row_count: usize,
    pub col_count: usize,
    /// Grid line X coordinates (`len == col_count + 1`).
    pub col_lines_x: Vec<f64>,
    /// Grid line Y coordinates (`len == row_count + 1`).
    pub row_lines_y: Vec<f64>,
    pub cells: Vec<BorderCellSpec>,
    pub row_borders: Vec<(usize, FourSideBorderSpec)>,
    pub row_group_borders: Vec<GroupBorderSpec>,
    pub col_borders: Vec<(usize, FourSideBorderSpec)>,
    pub col_group_borders: Vec<GroupBorderSpec>,
    pub table_borders: Option<FourSideBorderSpec>,
    pub precedence_mode: ConflictPrecedenceMode,
    pub corner_join_style: CornerJoinStyle,
    pub miter_limit: f64,
    pub rtl: bool,
}

/// Summary statistics for a solved [`BorderCollapseMatrix`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderMatrixStats {
    pub total_horizontal_edges: usize,
    pub total_vertical_edges: usize,
    pub visible_edges: usize,
    pub hidden_suppressed_edges: usize,
    pub internal_merged_edges: usize,
    pub corner_l_count: usize,
    pub tee_count: usize,
    pub cross_4way_count: usize,
    pub corner_polygon_count: usize,
    pub clipped_diagonal_segments: usize,
}

/// Complete solved border-collapse matrix, 4-way corner junction solutions, and clipped diagonals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderCollapseMatrix {
    pub row_count: usize,
    pub col_count: usize,
    pub col_lines_x: Vec<f64>,
    pub row_lines_y: Vec<f64>,
    /// Horizontal edges indexed as `h_edges[r][c]` for `r in 0..=row_count`, `c in 0..col_count`.
    pub h_edges: Vec<Vec<ResolvedBorderEdge>>,
    /// Vertical edges indexed as `v_edges[r][c]` for `r in 0..row_count`, `c in 0..=col_count`.
    pub v_edges: Vec<Vec<ResolvedBorderEdge>>,
    /// Corner junction solutions indexed as `junctions[r][c]` for `r in 0..=row_count`, `c in 0..=col_count`.
    pub junctions: Vec<Vec<CornerJunctionSolution>>,
    /// Clipped diagonal sets per cell that declared diagonal/center lines.
    pub clipped_diagonals: Vec<(ClippedCellDiagonals, RichBorderEdge, bool)>,
    pub stats: BorderMatrixStats,
}

impl BorderCollapseMatrix {
    /// Lookup resolved horizontal edge on grid row-line `r` (`0..=row_count`), column `c` (`0..col_count`).
    pub fn horizontal_edge(&self, r: usize, c: usize) -> Option<&ResolvedBorderEdge> {
        self.h_edges.get(r).and_then(|row| row.get(c))
    }

    /// Lookup resolved vertical edge on row `r` (`0..row_count`), grid col-line `c` (`0..=col_count`).
    pub fn vertical_edge(&self, r: usize, c: usize) -> Option<&ResolvedBorderEdge> {
        self.v_edges.get(r).and_then(|row| row.get(c))
    }

    /// Lookup solved 4-way corner junction at vertex `(r, c)` (`0..=row_count`, `0..=col_count`).
    pub fn junction(&self, r: usize, c: usize) -> Option<&CornerJunctionSolution> {
        self.junctions.get(r).and_then(|row| row.get(c))
    }

    /// Emit Paint IR v2 commands for all resolved collapsed borders, 4-way corner polygons,
    /// and clipped cell diagonals translated by `(origin_x, origin_y)`.
    pub fn emit_paint_commands(&self, origin_x: f64, origin_y: f64) -> Vec<PaintCommand> {
        let mut out = Vec::new();

        // 1. Emit trimmed horizontal edge strokes.
        for r in 0..=self.row_count {
            let y = origin_y + self.row_lines_y[r];
            for c in 0..self.col_count {
                let edge = self.h_edges[r][c];
                if !edge.is_visible() {
                    continue;
                }
                let trim_left = self.junctions[r][c].arm_trims[JunctionArm::East.index()];
                let trim_right = self.junctions[r][c + 1].arm_trims[JunctionArm::West.index()];
                let x1 = origin_x + self.col_lines_x[c] + trim_left;
                let x2 = origin_x + self.col_lines_x[c + 1] - trim_right;
                if x2 > x1 + GEOM_EPS {
                    let style = if r == self.row_count {
                        edge.style.flip_asymmetric().to_paint_style()
                    } else {
                        edge.style.to_paint_style()
                    };
                    emit_resolved_stroke(x1, y, x2, y, edge.width_px, style, edge.color, &mut out);
                }
            }
        }

        // 2. Emit trimmed vertical edge strokes.
        for r in 0..self.row_count {
            for c in 0..=self.col_count {
                let edge = self.v_edges[r][c];
                if !edge.is_visible() {
                    continue;
                }
                let x = origin_x + self.col_lines_x[c];
                let trim_top = self.junctions[r][c].arm_trims[JunctionArm::South.index()];
                let trim_bot = self.junctions[r + 1][c].arm_trims[JunctionArm::North.index()];
                let y1 = origin_y + self.row_lines_y[r] + trim_top;
                let y2 = origin_y + self.row_lines_y[r + 1] - trim_bot;
                if y2 > y1 + GEOM_EPS {
                    let style = if c == self.col_count {
                        edge.style.flip_asymmetric().to_paint_style()
                    } else {
                        edge.style.to_paint_style()
                    };
                    emit_resolved_stroke(x, y1, x, y2, edge.width_px, style, edge.color, &mut out);
                }
            }
        }

        // 3. Emit exact 4-way miter / bevel / notch corner junction polygons.
        for row_j in &self.junctions {
            for j in row_j {
                for poly in &j.polygons {
                    out.push(poly.to_paint_command(origin_x, origin_y));
                }
            }
        }

        // 4. Emit analytically clipped diagonal & center-line borders.
        for (clipped, edge, emit_clip) in &self.clipped_diagonals {
            emit_clipped_diagonal_commands(
                clipped, *edge, *emit_clip, origin_x, origin_y, &mut out,
            );
        }

        out
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_resolved_stroke(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    width_px: f64,
    paint_style: PaintBorderStyle,
    color: ColorRef,
    out: &mut Vec<PaintCommand>,
) {
    let plan = paint_style.resolve_stroke_plan(x1, y1, x2, y2, width_px, PaintColor::from(color));
    for stroke in plan.strokes {
        match stroke.geometry {
            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                out.push(PaintCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke: stroke.style,
                    color: stroke.color,
                    border_style: plan.border_style,
                });
            }
            StrokeGeometry::Path(path) => {
                out.push(PaintCommand::StrokePath {
                    path,
                    stroke: stroke.style,
                    color: stroke.color,
                });
            }
        }
    }
}

/// Solve the full 2D collapsed border matrix, 4-way corner junctions, and clipped cell diagonals.
pub fn solve_border_collapse_matrix(input: &BorderCollapseInput) -> BorderCollapseMatrix {
    let rows = input.row_count;
    let cols = input.col_count;
    if rows == 0 || cols == 0 {
        return BorderCollapseMatrix {
            row_count: rows,
            col_count: cols,
            col_lines_x: input.col_lines_x.clone(),
            row_lines_y: input.row_lines_y.clone(),
            h_edges: Vec::new(),
            v_edges: Vec::new(),
            junctions: Vec::new(),
            clipped_diagonals: Vec::new(),
            stats: BorderMatrixStats::default(),
        };
    }

    // Normalize grid line coordinates defensively if caller supplied shorter slices.
    let col_lines_x = if input.col_lines_x.len() == cols + 1 {
        input.col_lines_x.clone()
    } else {
        (0..=cols).map(|c| (c as f64) * 60.0).collect()
    };
    let row_lines_y = if input.row_lines_y.len() == rows + 1 {
        input.row_lines_y.clone()
    } else {
        (0..=rows).map(|r| (r as f64) * 24.0).collect()
    };

    // Build 2D occupancy map `owner[r][c] = Option<cell_idx_in_input>` to detect internal merged edges.
    let mut owner: Vec<Vec<Option<usize>>> = vec![vec![None; cols]; rows];
    for (idx, cell) in input.cells.iter().enumerate() {
        let r0 = cell.row.min(rows);
        let c0 = cell.col.min(cols);
        let r1 = r0.saturating_add(cell.row_span.max(1)).min(rows);
        let c1 = c0.saturating_add(cell.col_span.max(1)).min(cols);
        for row_vec in &mut owner[r0..r1] {
            for slot in &mut row_vec[c0..c1] {
                if slot.is_none() {
                    *slot = Some(idx);
                }
            }
        }
    }

    let mut h_cands: Vec<Vec<Vec<BorderCandidate>>> = vec![vec![Vec::new(); cols]; rows + 1];
    let mut v_cands: Vec<Vec<Vec<BorderCandidate>>> = vec![vec![Vec::new(); cols + 1]; rows];

    // Helper to push a candidate if present.
    let push_opt = |bucket: &mut Vec<BorderCandidate>,
                    decl: Option<(CollapseBorderStyle, HwpUnit, ColorRef)>,
                    origin: BorderOriginLevel,
                    row: usize,
                    col: usize,
                    side: EdgeSide,
                    cell_index: Option<usize>| {
        if let Some((style, width_hwp, color)) = decl {
            let sub = match side {
                EdgeSide::Top | EdgeSide::Left => 0,
                EdgeSide::Bottom | EdgeSide::Right => 1,
            };
            bucket.push(BorderCandidate {
                style,
                width_hwp,
                color,
                origin,
                reading_order: ReadingOrderKey::new(row, col, sub),
                side,
                cell_index,
            });
        }
    };

    // 1. Table outer frame borders (Origin = Table).
    if let Some(tb) = input.table_borders {
        #[allow(clippy::needless_range_loop)]
        for c in 0..cols {
            push_opt(
                &mut h_cands[0][c],
                tb.top,
                BorderOriginLevel::Table,
                0,
                c,
                EdgeSide::Top,
                None,
            );
            push_opt(
                &mut h_cands[rows][c],
                tb.bottom,
                BorderOriginLevel::Table,
                rows.saturating_sub(1),
                c,
                EdgeSide::Bottom,
                None,
            );
        }
        for (r, v_row) in v_cands.iter_mut().enumerate().take(rows) {
            push_opt(
                &mut v_row[0],
                tb.left,
                BorderOriginLevel::Table,
                r,
                0,
                EdgeSide::Left,
                None,
            );
            push_opt(
                &mut v_row[cols],
                tb.right,
                BorderOriginLevel::Table,
                r,
                cols.saturating_sub(1),
                EdgeSide::Right,
                None,
            );
        }
    }

    // 2. Column-group borders (Origin = ColumnGroup).
    for cg in &input.col_group_borders {
        let c0 = cg.start.min(cols);
        let c1 = cg.end.min(cols);
        if c0 >= c1 {
            continue;
        }
        #[allow(clippy::needless_range_loop)]
        for c in c0..c1 {
            push_opt(
                &mut h_cands[0][c],
                cg.borders.top,
                BorderOriginLevel::ColumnGroup,
                0,
                c,
                EdgeSide::Top,
                None,
            );
            push_opt(
                &mut h_cands[rows][c],
                cg.borders.bottom,
                BorderOriginLevel::ColumnGroup,
                rows.saturating_sub(1),
                c,
                EdgeSide::Bottom,
                None,
            );
        }
        for (r, v_row) in v_cands.iter_mut().enumerate().take(rows) {
            push_opt(
                &mut v_row[c0],
                cg.borders.left,
                BorderOriginLevel::ColumnGroup,
                r,
                c0,
                EdgeSide::Left,
                None,
            );
            push_opt(
                &mut v_row[c1],
                cg.borders.right,
                BorderOriginLevel::ColumnGroup,
                r,
                c1.saturating_sub(1),
                EdgeSide::Right,
                None,
            );
        }
    }

    // 3. Column borders (Origin = Column).
    for &(col_idx, cb) in &input.col_borders {
        if col_idx >= cols {
            continue;
        }
        push_opt(
            &mut h_cands[0][col_idx],
            cb.top,
            BorderOriginLevel::Column,
            0,
            col_idx,
            EdgeSide::Top,
            None,
        );
        push_opt(
            &mut h_cands[rows][col_idx],
            cb.bottom,
            BorderOriginLevel::Column,
            rows.saturating_sub(1),
            col_idx,
            EdgeSide::Bottom,
            None,
        );
        for (r, v_row) in v_cands.iter_mut().enumerate().take(rows) {
            push_opt(
                &mut v_row[col_idx],
                cb.left,
                BorderOriginLevel::Column,
                r,
                col_idx,
                EdgeSide::Left,
                None,
            );
            push_opt(
                &mut v_row[col_idx + 1],
                cb.right,
                BorderOriginLevel::Column,
                r,
                col_idx,
                EdgeSide::Right,
                None,
            );
        }
    }

    // 4. Row-group borders (Origin = RowGroup).
    for rg in &input.row_group_borders {
        let r0 = rg.start.min(rows);
        let r1 = rg.end.min(rows);
        if r0 >= r1 {
            continue;
        }
        #[allow(clippy::needless_range_loop)]
        for c in 0..cols {
            push_opt(
                &mut h_cands[r0][c],
                rg.borders.top,
                BorderOriginLevel::RowGroup,
                r0,
                c,
                EdgeSide::Top,
                None,
            );
            push_opt(
                &mut h_cands[r1][c],
                rg.borders.bottom,
                BorderOriginLevel::RowGroup,
                r1.saturating_sub(1),
                c,
                EdgeSide::Bottom,
                None,
            );
        }
        for (r, v_row) in v_cands.iter_mut().enumerate().take(r1).skip(r0) {
            push_opt(
                &mut v_row[0],
                rg.borders.left,
                BorderOriginLevel::RowGroup,
                r,
                0,
                EdgeSide::Left,
                None,
            );
            push_opt(
                &mut v_row[cols],
                rg.borders.right,
                BorderOriginLevel::RowGroup,
                r,
                cols.saturating_sub(1),
                EdgeSide::Right,
                None,
            );
        }
    }

    // 5. Row borders (Origin = Row).
    for &(row_idx, rb) in &input.row_borders {
        if row_idx >= rows {
            continue;
        }
        #[allow(clippy::needless_range_loop)]
        for c in 0..cols {
            push_opt(
                &mut h_cands[row_idx][c],
                rb.top,
                BorderOriginLevel::Row,
                row_idx,
                c,
                EdgeSide::Top,
                None,
            );
            push_opt(
                &mut h_cands[row_idx + 1][c],
                rb.bottom,
                BorderOriginLevel::Row,
                row_idx,
                c,
                EdgeSide::Bottom,
                None,
            );
        }
        push_opt(
            &mut v_cands[row_idx][0],
            rb.left,
            BorderOriginLevel::Row,
            row_idx,
            0,
            EdgeSide::Left,
            None,
        );
        push_opt(
            &mut v_cands[row_idx][cols],
            rb.right,
            BorderOriginLevel::Row,
            row_idx,
            cols.saturating_sub(1),
            EdgeSide::Right,
            None,
        );
    }

    // 6. Cell borders (Origin = Cell) around each cell's spanned perimeter.
    for cell in &input.cells {
        let r0 = cell.row.min(rows);
        let c0 = cell.col.min(cols);
        let r1 = r0.saturating_add(cell.row_span.max(1)).min(rows);
        let c1 = c0.saturating_add(cell.col_span.max(1)).min(cols);
        if r0 >= r1 || c0 >= c1 {
            continue;
        }
        #[allow(clippy::needless_range_loop)]
        for c in c0..c1 {
            push_opt(
                &mut h_cands[r0][c],
                cell.borders.top,
                BorderOriginLevel::Cell,
                r0,
                c0,
                EdgeSide::Top,
                Some(cell.cell_index),
            );
            push_opt(
                &mut h_cands[r1][c],
                cell.borders.bottom,
                BorderOriginLevel::Cell,
                r0,
                c0,
                EdgeSide::Bottom,
                Some(cell.cell_index),
            );
        }
        for v_row in &mut v_cands[r0..r1] {
            push_opt(
                &mut v_row[c0],
                cell.borders.left,
                BorderOriginLevel::Cell,
                r0,
                c0,
                EdgeSide::Left,
                Some(cell.cell_index),
            );
            push_opt(
                &mut v_row[c1],
                cell.borders.right,
                BorderOriginLevel::Cell,
                r0,
                c0,
                EdgeSide::Right,
                Some(cell.cell_index),
            );
        }
    }

    // Resolve every horizontal edge (suppressing edges internal to a vertically merged cell).
    let mut stats = BorderMatrixStats {
        total_horizontal_edges: (rows + 1) * cols,
        total_vertical_edges: rows * (cols + 1),
        ..BorderMatrixStats::default()
    };

    let mut h_edges = vec![vec![ResolvedBorderEdge::empty(); cols]; rows + 1];
    for r in 0..=rows {
        for c in 0..cols {
            let is_internal =
                r > 0 && r < rows && owner[r - 1][c].is_some() && owner[r - 1][c] == owner[r][c];
            let resolved = if is_internal {
                stats.internal_merged_edges += 1;
                ResolvedBorderEdge::internal_merged()
            } else {
                let res = resolve_border_conflict(&h_cands[r][c], input.precedence_mode, input.rtl);
                if res.is_hidden {
                    stats.hidden_suppressed_edges += 1;
                } else if res.is_visible() {
                    stats.visible_edges += 1;
                }
                res
            };
            h_edges[r][c] = resolved;
        }
    }

    // Resolve every vertical edge (suppressing edges internal to a horizontally merged cell).
    let mut v_edges = vec![vec![ResolvedBorderEdge::empty(); cols + 1]; rows];
    for r in 0..rows {
        for c in 0..=cols {
            let is_internal =
                c > 0 && c < cols && owner[r][c - 1].is_some() && owner[r][c - 1] == owner[r][c];
            let resolved = if is_internal {
                stats.internal_merged_edges += 1;
                ResolvedBorderEdge::internal_merged()
            } else {
                let res = resolve_border_conflict(&v_cands[r][c], input.precedence_mode, input.rtl);
                if res.is_hidden {
                    stats.hidden_suppressed_edges += 1;
                } else if res.is_visible() {
                    stats.visible_edges += 1;
                }
                res
            };
            v_edges[r][c] = resolved;
        }
    }

    // Solve all `(rows + 1) * (cols + 1)` 4-way corner junctions!
    let mut junctions = Vec::with_capacity(rows + 1);
    for r in 0..=rows {
        let mut row_j = Vec::with_capacity(cols + 1);
        for c in 0..=cols {
            let north = if r > 0 { Some(v_edges[r - 1][c]) } else { None };
            let east = if c < cols { Some(h_edges[r][c]) } else { None };
            let south = if r < rows { Some(v_edges[r][c]) } else { None };
            let west = if c > 0 { Some(h_edges[r][c - 1]) } else { None };

            let sol = solve_4way_corner_junction(
                r,
                c,
                col_lines_x[c],
                row_lines_y[r],
                [north, east, south, west],
                input.corner_join_style,
                input.miter_limit,
            );
            match sol.topology {
                JunctionTopology::CornerL => stats.corner_l_count += 1,
                JunctionTopology::Tee => stats.tee_count += 1,
                JunctionTopology::Cross4Way => stats.cross_4way_count += 1,
                _ => {}
            }
            stats.corner_polygon_count += sol.polygons.len();
            row_j.push(sol);
        }
        junctions.push(row_j);
    }

    // Solve clipped cell diagonals using the maximum resolved collapsed border width on each cell side.
    let mut clipped_diagonals = Vec::new();
    for cell in &input.cells {
        let Some(ref diag) = cell.diagonal else {
            continue;
        };
        if !diag.is_active() {
            continue;
        }
        let r0 = cell.row.min(rows);
        let c0 = cell.col.min(cols);
        let r1 = r0.saturating_add(cell.row_span.max(1)).min(rows);
        let c1 = c0.saturating_add(cell.col_span.max(1)).min(cols);
        if r0 >= r1 || c0 >= c1 {
            continue;
        }
        let outer_rect = RectPx {
            x: col_lines_x[c0],
            y: row_lines_y[r0],
            width: (col_lines_x[c1] - col_lines_x[c0]).max(0.0),
            height: (row_lines_y[r1] - row_lines_y[r0]).max(0.0),
        };
        let top_w = (c0..c1)
            .map(|c| h_edges[r0][c].width_px)
            .fold(0.0_f64, f64::max);
        let bot_w = (c0..c1)
            .map(|c| h_edges[r1][c].width_px)
            .fold(0.0_f64, f64::max);
        let left_w = (r0..r1)
            .map(|r| v_edges[r][c0].width_px)
            .fold(0.0_f64, f64::max);
        let right_w = (r0..r1)
            .map(|r| v_edges[r][c1].width_px)
            .fold(0.0_f64, f64::max);

        let clipped = clip_cell_diagonals(outer_rect, [top_w, right_w, bot_w, left_w], diag);
        stats.clipped_diagonal_segments += clipped.segments.len();
        clipped_diagonals.push((clipped, diag.edge, diag.emit_clip_commands));
    }

    BorderCollapseMatrix {
        row_count: rows,
        col_count: cols,
        col_lines_x,
        row_lines_y,
        h_edges,
        v_edges,
        junctions,
        clipped_diagonals,
        stats,
    }
}
