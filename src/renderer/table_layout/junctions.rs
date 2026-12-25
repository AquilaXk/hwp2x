//! Topological L/T/Cross-Junction Border Miter Solver & Edge Cache (Campaign 2, §2.2.6).
//!
//! Builds a vertex incidence graph across all `(row_count + 1) × (col_count + 1)` grid
//! intersections after Hancom shared-edge conflict resolution, classifying every vertex as:
//! - [`JunctionKind::Empty`] / [`JunctionKind::FreeEnd`] / [`JunctionKind::Straight`]
//! - [`JunctionKind::LCorner`]: crisp single-strand miters and per-strand outer-extend /
//!   inner-retract miters for double (`DoubleSlim`, `SlimThick`, `ThickSlim`), triple
//!   (`SlimThickSlim`), and 3D (`Thick3D`, `Slim3D`) borders so parallel channels turn 90°
//!   cleanly without crossing overlaps.
//! - [`JunctionKind::TJunction`]: continuous stem with flush-retracted abutting leg (no
//!   protruding ticks or stem-gap penetration).
//! - [`JunctionKind::CrossJunction`]: priority-ordered continuous axis with flush-retracted
//!   crossing axis, or matching multi-strand `+` cross-channel with 4 clean quadrant corners.

use crate::model::fills::{
    BorderLineStyle as ModelBorderStyle, CenterLineKind, RichBorderEdge, RichBorderFill,
};
use crate::paint::commands::{
    BorderLineStyle as PaintBorderStyle, LineCap, LineJoin, PaintColor, PaintCommand, StrokeStyle,
};
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::renderer::table_layout::borders::{
    border_style_priority, emit_border_edge_commands, emit_cell_diagonals, flip_asymmetric_style,
    model_style_to_paint_style, resolve_shared_edge,
};
use crate::renderer::table_layout::sizing::PositionedTable;
use crate::units::{ColorRef, RectPx};
use serde::{Deserialize, Serialize};

const JUNCTION_EPS: f64 = 1e-6;

/// One concrete parallel stroke strand of a resolved border edge.
///
/// Uses canonical screen-axis offsets:
/// - Horizontal edges: `axis_offset < 0` is North (top), `axis_offset > 0` is South (bottom).
/// - Vertical edges: `axis_offset < 0` is West (left), `axis_offset > 0` is East (right).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BorderStrand {
    pub axis_offset: f64,
    pub width: f64,
    pub color: PaintColor,
    pub stroke_style: StrokeStyle,
}

impl BorderStrand {
    /// Minimum coordinate offset covered by this strand (`axis_offset - width / 2`).
    #[inline]
    pub fn min_extent(&self) -> f64 {
        self.axis_offset - self.width * 0.5
    }

    /// Maximum coordinate offset covered by this strand (`axis_offset + width / 2`).
    #[inline]
    pub fn max_extent(&self) -> f64 {
        self.axis_offset + self.width * 0.5
    }
}

/// Pre-resolved border edge cached in [`BorderEdgeCache`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedGridEdge {
    pub visible: bool,
    pub edge: RichBorderEdge,
    pub paint_style: PaintBorderStyle,
    pub width_px: f64,
    pub priority: u8,
    pub luma: u32,
    pub flip_asymmetric: bool,
    pub strands: Vec<BorderStrand>,
}

impl Default for ResolvedGridEdge {
    fn default() -> Self {
        Self {
            visible: false,
            edge: RichBorderEdge::default(),
            paint_style: PaintBorderStyle::None,
            width_px: 0.0,
            priority: 0,
            luma: u32::MAX,
            flip_asymmetric: false,
            strands: Vec::new(),
        }
    }
}

impl ResolvedGridEdge {
    /// Build a [`ResolvedGridEdge`] from a Hancom [`RichBorderEdge`] and orientation flip flag.
    pub fn from_edge(edge: RichBorderEdge, flip_asymmetric: bool) -> Self {
        if edge.style == ModelBorderStyle::None {
            return Self::default();
        }
        let width_px = hwp_unit_to_px(edge.width).max(0.0);
        if width_px <= JUNCTION_EPS {
            return Self::default();
        }
        let mut paint_style = model_style_to_paint_style(edge.style);
        if flip_asymmetric {
            paint_style = flip_asymmetric_style(paint_style);
        }
        let color = PaintColor::from(edge.color);
        let strands = decompose_border_strands(paint_style, width_px, color);
        Self {
            visible: true,
            edge,
            paint_style,
            width_px,
            priority: border_style_priority(edge.style),
            luma: color_luma_key(edge.color),
            flip_asymmetric,
            strands,
        }
    }

    /// Outer negative-axis half-extent (`>= 0`, distance toward North for horizontal or West for vertical).
    pub fn neg_extent(&self) -> f64 {
        if self.strands.is_empty() {
            return self.width_px * 0.5;
        }
        self.strands
            .iter()
            .map(|s| (-s.min_extent()).max(0.0))
            .fold(0.0f64, f64::max)
            .max(self.width_px * 0.5)
    }

    /// Outer positive-axis half-extent (`>= 0`, distance toward South for horizontal or East for vertical).
    pub fn pos_extent(&self) -> f64 {
        if self.strands.is_empty() {
            return self.width_px * 0.5;
        }
        self.strands
            .iter()
            .map(|s| s.max_extent().max(0.0))
            .fold(0.0f64, f64::max)
            .max(self.width_px * 0.5)
    }

    /// Precedence tuple for comparing horizontal vs vertical axes at a 4-way cross-junction.
    /// Higher tuple wins: thicker > higher style priority > darker color (`u32::MAX - luma`).
    pub fn rank_key(&self) -> (u32, u8, u32) {
        let width_key = (self.width_px * 1000.0).round() as u32;
        (width_key, self.priority, u32::MAX.saturating_sub(self.luma))
    }

    /// Whether this border style has open parallel channels (`Double`/`Triple` multi-strand).
    pub const fn is_parallel_channel_style(&self) -> bool {
        matches!(
            self.paint_style,
            PaintBorderStyle::DoubleSlim
                | PaintBorderStyle::SlimThick
                | PaintBorderStyle::ThickSlim
                | PaintBorderStyle::SlimThickSlim
        )
    }

    /// Whether this border decomposes into multiple parallel straight strands (double/triple/3D).
    pub fn is_multi_strand(&self) -> bool {
        self.strands.len() > 1
    }
}

#[inline]
const fn color_luma_key(c: ColorRef) -> u32 {
    299 * (c.r as u32) + 587 * (c.g as u32) + 114 * (c.b as u32)
}

/// Decompose a [`PaintBorderStyle`] into canonical screen-axis parallel [`BorderStrand`]s
/// matching `PaintBorderStyle::resolve_stroke_plan` geometry exactly.
///
/// Strands are ordered strictly ascending by `axis_offset` (negative/outer -> positive/inner).
pub fn decompose_border_strands(
    style: PaintBorderStyle,
    width: f64,
    color: PaintColor,
) -> Vec<BorderStrand> {
    if style == PaintBorderStyle::None || width <= JUNCTION_EPS {
        return Vec::new();
    }
    let unit = width.max(0.75);
    match style {
        PaintBorderStyle::None => Vec::new(),
        PaintBorderStyle::Solid | PaintBorderStyle::Wave | PaintBorderStyle::DoubleWave => {
            vec![BorderStrand {
                axis_offset: 0.0,
                width,
                color,
                stroke_style: StrokeStyle::solid(width),
            }]
        }
        PaintBorderStyle::Dash => vec![BorderStrand {
            axis_offset: 0.0,
            width,
            color,
            stroke_style: StrokeStyle::dashed(width, vec![3.0 * unit, 2.0 * unit]),
        }],
        PaintBorderStyle::Dot => vec![BorderStrand {
            axis_offset: 0.0,
            width,
            color,
            stroke_style: StrokeStyle::dashed(width, vec![unit, unit]),
        }],
        PaintBorderStyle::DashDot => vec![BorderStrand {
            axis_offset: 0.0,
            width,
            color,
            stroke_style: StrokeStyle::dashed(
                width,
                vec![4.0 * unit, 2.0 * unit, unit, 2.0 * unit],
            ),
        }],
        PaintBorderStyle::DashDotDot => vec![BorderStrand {
            axis_offset: 0.0,
            width,
            color,
            stroke_style: StrokeStyle::dashed(
                width,
                vec![4.0 * unit, 1.5 * unit, unit, 1.5 * unit, unit, 1.5 * unit],
            ),
        }],
        PaintBorderStyle::LongDash => vec![BorderStrand {
            axis_offset: 0.0,
            width,
            color,
            stroke_style: StrokeStyle::dashed(width, vec![6.0 * unit, 2.0 * unit]),
        }],
        PaintBorderStyle::CircleDot => vec![BorderStrand {
            axis_offset: 0.0,
            width,
            color,
            stroke_style: StrokeStyle {
                width,
                dash_array: vec![0.01, 2.5 * unit],
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
        }],
        PaintBorderStyle::DoubleSlim => {
            let w = (width / 3.0).max(0.4);
            let off = w;
            vec![
                BorderStrand {
                    axis_offset: -off,
                    width: w,
                    color,
                    stroke_style: StrokeStyle::solid(w),
                },
                BorderStrand {
                    axis_offset: off,
                    width: w,
                    color,
                    stroke_style: StrokeStyle::solid(w),
                },
            ]
        }
        PaintBorderStyle::SlimThick => {
            let slim = (width * 0.25).max(0.35);
            let thick = (width * 0.50).max(0.70);
            let half_total = width * 0.5;
            vec![
                BorderStrand {
                    axis_offset: -half_total + slim * 0.5,
                    width: slim,
                    color,
                    stroke_style: StrokeStyle::solid(slim),
                },
                BorderStrand {
                    axis_offset: half_total - thick * 0.5,
                    width: thick,
                    color,
                    stroke_style: StrokeStyle::solid(thick),
                },
            ]
        }
        PaintBorderStyle::ThickSlim => {
            let thick = (width * 0.50).max(0.70);
            let slim = (width * 0.25).max(0.35);
            let half_total = width * 0.5;
            vec![
                BorderStrand {
                    axis_offset: -half_total + thick * 0.5,
                    width: thick,
                    color,
                    stroke_style: StrokeStyle::solid(thick),
                },
                BorderStrand {
                    axis_offset: half_total - slim * 0.5,
                    width: slim,
                    color,
                    stroke_style: StrokeStyle::solid(slim),
                },
            ]
        }
        PaintBorderStyle::SlimThickSlim => {
            let slim = (width * 0.20).max(0.30);
            let thick = (width * 0.36).max(0.55);
            let half_total = width * 0.5;
            vec![
                BorderStrand {
                    axis_offset: -half_total + slim * 0.5,
                    width: slim,
                    color,
                    stroke_style: StrokeStyle::solid(slim),
                },
                BorderStrand {
                    axis_offset: 0.0,
                    width: thick,
                    color,
                    stroke_style: StrokeStyle::solid(thick),
                },
                BorderStrand {
                    axis_offset: half_total - slim * 0.5,
                    width: slim,
                    color,
                    stroke_style: StrokeStyle::solid(slim),
                },
            ]
        }
        PaintBorderStyle::Thick3D | PaintBorderStyle::Thick3DReverse => {
            let reversed = style == PaintBorderStyle::Thick3DReverse;
            let hi = color.lighten(0.55);
            let lo = color.darken(0.45);
            let (top_c, bot_c) = if reversed { (lo, hi) } else { (hi, lo) };
            let band = (width / 3.0).max(0.5);
            vec![
                BorderStrand {
                    axis_offset: -band,
                    width: band,
                    color: top_c,
                    stroke_style: StrokeStyle::solid(band),
                },
                BorderStrand {
                    axis_offset: 0.0,
                    width: band,
                    color,
                    stroke_style: StrokeStyle::solid(band),
                },
                BorderStrand {
                    axis_offset: band,
                    width: band,
                    color: bot_c,
                    stroke_style: StrokeStyle::solid(band),
                },
            ]
        }
        PaintBorderStyle::Slim3D | PaintBorderStyle::Slim3DReverse => {
            let reversed = style == PaintBorderStyle::Slim3DReverse;
            let hi = color.lighten(0.60);
            let lo = color.darken(0.50);
            let (top_c, bot_c) = if reversed { (lo, hi) } else { (hi, lo) };
            let band = (width * 0.45).max(0.4);
            let off = band * 0.55;
            vec![
                BorderStrand {
                    axis_offset: -off,
                    width: band,
                    color: top_c,
                    stroke_style: StrokeStyle::solid(band),
                },
                BorderStrand {
                    axis_offset: off,
                    width: band,
                    color: bot_c,
                    stroke_style: StrokeStyle::solid(band),
                },
            ]
        }
    }
}

/// Topological classification of a grid vertex `(r, c)` based on its 4 incident edges `N, S, W, E`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JunctionKind {
    /// 0 visible incident edges.
    Empty,
    /// 1 visible incident edge (flush termination).
    FreeEnd,
    /// 2 collinear visible edges (`N+S` or `W+E`).
    Straight,
    /// 2 perpendicular visible edges (`N+E`, `N+W`, `S+E`, `S+W`).
    LCorner,
    /// 3 visible edges (2 collinear stem + 1 perpendicular abutting leg).
    TJunction,
    /// All 4 incident edges visible (`+`).
    CrossJunction,
}

/// Endpoint adjustment (in pixels along the edge tangent) for every strand of an edge:
/// - `start_delta > 0`: extend outward past start vertex; `< 0`: retract inward from start vertex.
/// - `end_delta > 0`: extend outward past end vertex; `< 0`: retract inward from end vertex.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StrandEndpointTrim {
    pub start_delta: f64,
    pub end_delta: f64,
}

/// Pre-resolved horizontal and vertical edge cache for a collapsed table grid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BorderEdgeCache {
    pub nrows: usize,
    pub ncols: usize,
    /// Row-major `(nrows + 1) × ncols` horizontal edges (`idx = r * ncols + c`).
    pub h_edges: Vec<ResolvedGridEdge>,
    /// Row-major `nrows × (ncols + 1)` vertical edges (`idx = r * (ncols + 1) + c`).
    pub v_edges: Vec<ResolvedGridEdge>,
}

impl BorderEdgeCache {
    /// Resolve and cache every elementary horizontal and vertical edge of `table`.
    pub fn build(
        table: &PositionedTable,
        cell_bfs: &[RichBorderFill],
        table_border_fill: Option<&RichBorderFill>,
    ) -> Self {
        let nrows = table.grid.row_count;
        let ncols = table.grid.col_count;
        let mut h_edges = Vec::with_capacity((nrows + 1) * ncols);
        let mut v_edges = Vec::with_capacity(nrows * (ncols + 1));

        // 1. Horizontal edges: r = 0..=nrows, c = 0..ncols.
        for r in 0..=nrows {
            let is_bottom = r == nrows;
            for c in 0..ncols {
                let above = if r > 0 {
                    table.grid.slot_at(r - 1, c)
                } else {
                    None
                };
                let below = if r < nrows {
                    table.grid.slot_at(r, c)
                } else {
                    None
                };

                if let (Some(a), Some(b)) = (above, below)
                    && a.cell_index == b.cell_index
                {
                    h_edges.push(ResolvedGridEdge::default());
                    continue;
                }

                let edge_above = above.map(|s| cell_bfs[s.cell_index].bottom);
                let edge_below = below.map(|s| cell_bfs[s.cell_index].top);
                let outer_fallback = if r == 0 {
                    table_border_fill.map(|t| t.top)
                } else if is_bottom {
                    table_border_fill.map(|t| t.bottom)
                } else {
                    None
                };

                let winning = match (edge_above, edge_below) {
                    (Some(ea), Some(eb)) => resolve_shared_edge(ea, eb),
                    (Some(ea), None) => match outer_fallback {
                        Some(of) => resolve_shared_edge(ea, of),
                        None => ea,
                    },
                    (None, Some(eb)) => match outer_fallback {
                        Some(of) => resolve_shared_edge(of, eb),
                        None => eb,
                    },
                    (None, None) => outer_fallback.unwrap_or_default(),
                };

                h_edges.push(ResolvedGridEdge::from_edge(winning, is_bottom));
            }
        }

        // 2. Vertical edges: r = 0..nrows, c = 0..=ncols.
        for r in 0..nrows {
            for c in 0..=ncols {
                let is_right = c == ncols;
                let left = if c > 0 {
                    table.grid.slot_at(r, c - 1)
                } else {
                    None
                };
                let right = if c < ncols {
                    table.grid.slot_at(r, c)
                } else {
                    None
                };

                if let (Some(l), Some(ri)) = (left, right)
                    && l.cell_index == ri.cell_index
                {
                    v_edges.push(ResolvedGridEdge::default());
                    continue;
                }

                let edge_left = left.map(|s| cell_bfs[s.cell_index].right);
                let edge_right = right.map(|s| cell_bfs[s.cell_index].left);
                let outer_fallback = if c == 0 {
                    table_border_fill.map(|t| t.left)
                } else if is_right {
                    table_border_fill.map(|t| t.right)
                } else {
                    None
                };

                let winning = match (edge_left, edge_right) {
                    (Some(el), Some(er)) => resolve_shared_edge(el, er),
                    (Some(el), None) => match outer_fallback {
                        Some(of) => resolve_shared_edge(el, of),
                        None => el,
                    },
                    (None, Some(er)) => match outer_fallback {
                        Some(of) => resolve_shared_edge(of, er),
                        None => er,
                    },
                    (None, None) => outer_fallback.unwrap_or_default(),
                };

                v_edges.push(ResolvedGridEdge::from_edge(winning, is_right));
            }
        }

        Self {
            nrows,
            ncols,
            h_edges,
            v_edges,
        }
    }

    #[inline]
    pub fn h_edge(&self, r: usize, c: usize) -> Option<&ResolvedGridEdge> {
        if r <= self.nrows && c < self.ncols {
            self.h_edges.get(r * self.ncols + c)
        } else {
            None
        }
    }

    #[inline]
    pub fn v_edge(&self, r: usize, c: usize) -> Option<&ResolvedGridEdge> {
        if r < self.nrows && c <= self.ncols {
            self.v_edges.get(r * (self.ncols + 1) + c)
        } else {
            None
        }
    }
}

/// Complete vertex topology graph over a table's `(nrows + 1) × (ncols + 1)` grid intersections.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BorderJunctionGraph {
    pub cache: BorderEdgeCache,
    /// Row-major `(nrows + 1) × (ncols + 1)` vertex classifications.
    pub vertices: Vec<JunctionKind>,
}

impl BorderJunctionGraph {
    /// Build the topological junction graph from a [`PositionedTable`] and resolved [`RichBorderFill`]s.
    pub fn build(
        table: &PositionedTable,
        cell_bfs: &[RichBorderFill],
        table_border_fill: Option<&RichBorderFill>,
    ) -> Self {
        let cache = BorderEdgeCache::build(table, cell_bfs, table_border_fill);
        let v_rows = cache.nrows + 1;
        let v_cols = cache.ncols + 1;
        let mut vertices = Vec::with_capacity(v_rows * v_cols);

        for r in 0..v_rows {
            for c in 0..v_cols {
                let n = r > 0 && cache.v_edge(r - 1, c).is_some_and(|e| e.visible);
                let s = r < cache.nrows && cache.v_edge(r, c).is_some_and(|e| e.visible);
                let w = c > 0 && cache.h_edge(r, c - 1).is_some_and(|e| e.visible);
                let e = c < cache.ncols && cache.h_edge(r, c).is_some_and(|ed| ed.visible);
                vertices.push(classify_vertex(n, s, w, e));
            }
        }

        Self { cache, vertices }
    }

    /// Return the topological [`JunctionKind`] at grid vertex `(r, c)`.
    #[inline]
    pub fn vertex_kind(&self, r: usize, c: usize) -> JunctionKind {
        let v_cols = self.cache.ncols + 1;
        self.vertices
            .get(r * v_cols + c)
            .copied()
            .unwrap_or(JunctionKind::Empty)
    }

    fn incident_edges(
        &self,
        r: usize,
        c: usize,
    ) -> (
        Option<&ResolvedGridEdge>,
        Option<&ResolvedGridEdge>,
        Option<&ResolvedGridEdge>,
        Option<&ResolvedGridEdge>,
    ) {
        let n = (r > 0)
            .then(|| self.cache.v_edge(r - 1, c))
            .flatten()
            .filter(|e| e.visible);
        let s = (r < self.cache.nrows)
            .then(|| self.cache.v_edge(r, c))
            .flatten()
            .filter(|e| e.visible);
        let w = (c > 0)
            .then(|| self.cache.h_edge(r, c - 1))
            .flatten()
            .filter(|e| e.visible);
        let e = (c < self.cache.ncols)
            .then(|| self.cache.h_edge(r, c))
            .flatten()
            .filter(|ed| ed.visible);
        (n, s, w, e)
    }

    /// Compute exact per-strand `(start_delta, end_delta)` for horizontal edge `(r, c)` running
    /// from vertex `(r, c)` to `(r, c + 1)`.
    pub fn horizontal_edge_trims(&self, r: usize, c: usize) -> Vec<StrandEndpointTrim> {
        let Some(edge) = self.cache.h_edge(r, c).filter(|e| e.visible) else {
            return Vec::new();
        };
        let start_deltas = self.compute_h_endpoint_deltas(edge, r, c, 1.0);
        let end_deltas = self.compute_h_endpoint_deltas(edge, r, c + 1, -1.0);
        start_deltas
            .into_iter()
            .zip(end_deltas)
            .map(|(s, e)| StrandEndpointTrim {
                start_delta: s,
                end_delta: e,
            })
            .collect()
    }

    /// Compute exact per-strand `(start_delta, end_delta)` for vertical edge `(r, c)` running
    /// from vertex `(r, c)` to `(r + 1, c)`.
    pub fn vertical_edge_trims(&self, r: usize, c: usize) -> Vec<StrandEndpointTrim> {
        let Some(edge) = self.cache.v_edge(r, c).filter(|e| e.visible) else {
            return Vec::new();
        };
        let start_deltas = self.compute_v_endpoint_deltas(edge, r, c, 1.0);
        let end_deltas = self.compute_v_endpoint_deltas(edge, r + 1, c, -1.0);
        start_deltas
            .into_iter()
            .zip(end_deltas)
            .map(|(s, e)| StrandEndpointTrim {
                start_delta: s,
                end_delta: e,
            })
            .collect()
    }

    /// Compute per-strand endpoint delta at vertex `(r, c)` for a horizontal edge departing
    /// in direction `dir_h` (`+1.0` = East from left vertex, `-1.0` = West from right vertex).
    fn compute_h_endpoint_deltas(
        &self,
        edge: &ResolvedGridEdge,
        r: usize,
        c: usize,
        dir_h: f64,
    ) -> Vec<f64> {
        let count = edge.strands.len().max(1);
        let (n, s, w, e) = self.incident_edges(r, c);
        let kind = self.vertex_kind(r, c);
        let opposite_h = if dir_h > 0.0 { w } else { e };

        match kind {
            JunctionKind::Empty | JunctionKind::FreeEnd | JunctionKind::Straight => {
                vec![0.0; count]
            }
            JunctionKind::LCorner => {
                let (perp, dir_v) = match (n, s) {
                    (Some(nv), None) => (nv, -1.0),
                    (None, Some(sv)) => (sv, 1.0),
                    _ => return vec![0.0; count],
                };
                compute_l_corner_deltas(edge, perp, dir_h, dir_v)
            }
            JunctionKind::TJunction => {
                if opposite_h.is_some() {
                    // Horizontal axis is the continuous stem -> passes straight through!
                    vec![0.0; count]
                } else {
                    // Horizontal edge is the abutting leg meeting continuous vertical stem (N + S).
                    // Retract flush to the facing side of the vertical stem!
                    let facing_extent = if dir_h > 0.0 {
                        // Edge departs East -> abuts the East (+X) face of the vertical stem.
                        max_pos_extent(n, s)
                    } else {
                        // Edge departs West -> abuts the West (-X) face of the vertical stem.
                        max_neg_extent(n, s)
                    };
                    vec![-facing_extent; count]
                }
            }
            JunctionKind::CrossJunction => {
                let h_rank = max_rank(w, e);
                let v_rank = max_rank(n, s);
                let both_channel = edge.is_parallel_channel_style()
                    && n.is_some_and(|v| v.is_parallel_channel_style())
                    && s.is_some_and(|v| v.is_parallel_channel_style());

                if both_channel {
                    // Matching multi-strand cross: keep central whitespace '+' channel cleanly open!
                    compute_multi_strand_cross_deltas(edge, n, s, dir_h)
                } else if h_rank >= v_rank {
                    // Horizontal axis wins priority -> runs continuously through the cross.
                    vec![0.0; count]
                } else {
                    // Vertical axis wins priority -> horizontal leg retracts flush to vertical axis face.
                    let facing_extent = if dir_h > 0.0 {
                        max_pos_extent(n, s)
                    } else {
                        max_neg_extent(n, s)
                    };
                    vec![-facing_extent; count]
                }
            }
        }
    }

    /// Compute per-strand endpoint delta at vertex `(r, c)` for a vertical edge departing
    /// in direction `dir_v` (`+1.0` = South from top vertex, `-1.0` = North from bottom vertex).
    fn compute_v_endpoint_deltas(
        &self,
        edge: &ResolvedGridEdge,
        r: usize,
        c: usize,
        dir_v: f64,
    ) -> Vec<f64> {
        let count = edge.strands.len().max(1);
        let (n, s, w, e) = self.incident_edges(r, c);
        let kind = self.vertex_kind(r, c);
        let opposite_v = if dir_v > 0.0 { n } else { s };

        match kind {
            JunctionKind::Empty | JunctionKind::FreeEnd | JunctionKind::Straight => {
                vec![0.0; count]
            }
            JunctionKind::LCorner => {
                let (perp, dir_h) = match (w, e) {
                    (Some(wh), None) => (wh, -1.0),
                    (None, Some(eh)) => (eh, 1.0),
                    _ => return vec![0.0; count],
                };
                compute_l_corner_deltas(edge, perp, dir_v, dir_h)
            }
            JunctionKind::TJunction => {
                if opposite_v.is_some() {
                    // Vertical axis is the continuous stem -> passes straight through!
                    vec![0.0; count]
                } else {
                    // Vertical edge is the abutting leg meeting continuous horizontal stem (W + E).
                    let facing_extent = if dir_v > 0.0 {
                        // Edge departs South -> abuts the South (+Y) face of the horizontal stem.
                        max_pos_extent(w, e)
                    } else {
                        // Edge departs North -> abuts the North (-Y) face of the horizontal stem.
                        max_neg_extent(w, e)
                    };
                    vec![-facing_extent; count]
                }
            }
            JunctionKind::CrossJunction => {
                let h_rank = max_rank(w, e);
                let v_rank = max_rank(n, s);
                let both_channel = edge.is_parallel_channel_style()
                    && w.is_some_and(|h| h.is_parallel_channel_style())
                    && e.is_some_and(|h| h.is_parallel_channel_style());

                if both_channel {
                    compute_multi_strand_cross_deltas(edge, w, e, dir_v)
                } else if v_rank > h_rank {
                    vec![0.0; count]
                } else {
                    let facing_extent = if dir_v > 0.0 {
                        max_pos_extent(w, e)
                    } else {
                        max_neg_extent(w, e)
                    };
                    vec![-facing_extent; count]
                }
            }
        }
    }
}

/// Classify a vertex from the 4 incident edge visibility bits `(N, S, W, E)`.
pub const fn classify_vertex(n: bool, s: bool, w: bool, e: bool) -> JunctionKind {
    let deg = (n as u8) + (s as u8) + (w as u8) + (e as u8);
    match deg {
        0 => JunctionKind::Empty,
        1 => JunctionKind::FreeEnd,
        2 => {
            if (n && s) || (w && e) {
                JunctionKind::Straight
            } else {
                JunctionKind::LCorner
            }
        }
        3 => JunctionKind::TJunction,
        _ => JunctionKind::CrossJunction,
    }
}

/// Exact L-corner per-strand miter calculation matching exterior-to-interior strands between
/// `self_edge` (departing in `dir_self`) and `perp_edge` (departing in `dir_perp`).
///
/// - Single-strand: extends by `+perp_edge.width_px / 2.0`.
/// - Multi-strand: pairs strand `k` (ordered exterior -> interior along `-dir_perp .. +dir_perp`)
///   with `perp_edge`'s strand `k'` (ordered exterior -> interior along `-dir_self .. +dir_self`),
///   returning `delta = -dir_self * perp_strand.axis_offset + perp_strand.width * 0.5`.
fn compute_l_corner_deltas(
    self_edge: &ResolvedGridEdge,
    perp_edge: &ResolvedGridEdge,
    dir_self: f64,
    dir_perp: f64,
) -> Vec<f64> {
    let n_self = self_edge.strands.len();
    let n_perp = perp_edge.strands.len();
    if n_self == 0 {
        return Vec::new();
    }
    if n_self == 1 && n_perp <= 1 {
        let ext = if dir_self > 0.0 {
            perp_edge.neg_extent()
        } else {
            perp_edge.pos_extent()
        };
        return vec![ext];
    }

    // Order perp strands from exterior (-dir_self) to interior (+dir_self).
    // Since `strands` are sorted ascending by `axis_offset` (negative -> positive):
    // - If `dir_self > 0`: index 0 is negative (exterior), index last is positive (interior).
    // - If `dir_self < 0`: index last is positive (exterior), index 0 is negative (interior).
    let perp_ext_to_int: Vec<&BorderStrand> = if dir_self > 0.0 {
        perp_edge.strands.iter().collect()
    } else {
        perp_edge.strands.iter().rev().collect()
    };

    let mut deltas = vec![0.0f64; n_self];
    for (raw_idx, _) in self_edge.strands.iter().enumerate() {
        // Exterior-to-interior rank of `raw_idx` along `dir_perp`:
        // - If `dir_perp > 0`: negative offset (idx 0) is exterior, positive (last) is interior.
        // - If `dir_perp < 0`: positive offset (last) is exterior, negative (idx 0) is interior.
        let rank = if dir_perp > 0.0 {
            raw_idx
        } else {
            n_self - 1 - raw_idx
        };

        let paired = if perp_ext_to_int.is_empty() {
            None
        } else if n_self == perp_ext_to_int.len() {
            Some(perp_ext_to_int[rank])
        } else if n_self == 1 {
            // Single strand meeting multi-strand: extend to outer face of perp_edge.
            Some(perp_ext_to_int[0])
        } else {
            // Map proportional rank from exterior (0) to interior (last).
            let mapped = (rank * (perp_ext_to_int.len() - 1)) / (n_self - 1);
            Some(perp_ext_to_int[mapped])
        };

        deltas[raw_idx] = match paired {
            Some(ps) => -dir_self * ps.axis_offset + ps.width * 0.5,
            None => perp_edge.width_px * 0.5,
        };
    }
    deltas
}

/// Multi-strand `+` cross-junction deltas keeping the central parallel whitespace channel(s) open.
///
/// For 2-strand double borders (`DoubleSlim`/`SlimThick`/`ThickSlim`), every strand retracts to
/// stop at the inner face of the perpendicular axis's facing strand (`-dir * facing_off + facing_w/2`),
/// forming 4 crisp mitered quadrant corners with an open central `+` channel.
/// For 3-strand (`SlimThickSlim`), the center strand runs continuously (`0.0`) while the outer
/// two strands retract cleanly to form open parallel channels around the center cross.
fn compute_multi_strand_cross_deltas(
    edge: &ResolvedGridEdge,
    perp_a: Option<&ResolvedGridEdge>,
    perp_b: Option<&ResolvedGridEdge>,
    dir_self: f64,
) -> Vec<f64> {
    let n = edge.strands.len();
    if n == 0 {
        return Vec::new();
    }

    // Find the facing strand on the perpendicular axis (the strand on the `+dir_self` side).
    let facing_strand = [perp_a, perp_b]
        .into_iter()
        .flatten()
        .filter_map(|p| {
            if dir_self > 0.0 {
                p.strands.last()
            } else {
                p.strands.first()
            }
        })
        .max_by(|a, b| a.axis_offset.abs().total_cmp(&b.axis_offset.abs()));

    let channel_retract = match facing_strand {
        Some(fs) => -(fs.axis_offset.abs() - fs.width * 0.5).max(0.0),
        None => -max_facing_extent(perp_a, perp_b, dir_self),
    };

    let mut deltas = vec![channel_retract; n];
    if n == 3 {
        // Middle bar of SlimThickSlim passes continuously through the cross center.
        deltas[1] = 0.0;
    }
    deltas
}

fn max_neg_extent(a: Option<&ResolvedGridEdge>, b: Option<&ResolvedGridEdge>) -> f64 {
    [a, b]
        .into_iter()
        .flatten()
        .map(ResolvedGridEdge::neg_extent)
        .fold(0.0f64, f64::max)
}

fn max_pos_extent(a: Option<&ResolvedGridEdge>, b: Option<&ResolvedGridEdge>) -> f64 {
    [a, b]
        .into_iter()
        .flatten()
        .map(ResolvedGridEdge::pos_extent)
        .fold(0.0f64, f64::max)
}

fn max_facing_extent(
    a: Option<&ResolvedGridEdge>,
    b: Option<&ResolvedGridEdge>,
    dir_self: f64,
) -> f64 {
    if dir_self > 0.0 {
        max_pos_extent(a, b)
    } else {
        max_neg_extent(a, b)
    }
}

fn max_rank(a: Option<&ResolvedGridEdge>, b: Option<&ResolvedGridEdge>) -> (u32, u8, u32) {
    [a, b]
        .into_iter()
        .flatten()
        .map(ResolvedGridEdge::rank_key)
        .max()
        .unwrap_or((0, 0, 0))
}

/// Emit Paint IR v2 commands for a single resolved horizontal or vertical segment using its
/// computed per-strand [`StrandEndpointTrim`]s.
#[allow(clippy::too_many_arguments)]
fn emit_trimmed_edge_commands(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    is_horizontal: bool,
    resolved: &ResolvedGridEdge,
    trims: &[StrandEndpointTrim],
    out: &mut Vec<PaintCommand>,
) {
    if !resolved.visible {
        return;
    }

    // Wave / DoubleWave use sinusoidal VectorPaths; delegate to standard stroke plan with outer trim.
    if matches!(
        resolved.paint_style,
        PaintBorderStyle::Wave | PaintBorderStyle::DoubleWave
    ) {
        let trim0 = trims.first().copied().unwrap_or(StrandEndpointTrim {
            start_delta: 0.0,
            end_delta: 0.0,
        });
        let (ax1, ay1, ax2, ay2) = if is_horizontal {
            (x1 - trim0.start_delta, y1, x2 + trim0.end_delta, y2)
        } else {
            (x1, y1 - trim0.start_delta, x2, y2 + trim0.end_delta)
        };
        emit_border_edge_commands(
            ax1,
            ay1,
            ax2,
            ay2,
            resolved.edge,
            resolved.flip_asymmetric,
            0.0,
            out,
        );
        return;
    }

    for (strand, trim) in resolved.strands.iter().zip(trims.iter()) {
        let (sx1, sy1, sx2, sy2) = if is_horizontal {
            let sy = y1 + strand.axis_offset;
            (x1 - trim.start_delta, sy, x2 + trim.end_delta, sy)
        } else {
            let sx = x1 + strand.axis_offset;
            (sx, y1 - trim.start_delta, sx, y2 + trim.end_delta)
        };

        // Guard against completely retracted zero/negative-length micro-segments.
        let seg_len = if is_horizontal { sx2 - sx1 } else { sy2 - sy1 };
        if seg_len <= JUNCTION_EPS {
            continue;
        }

        out.push(PaintCommand::StrokeLine {
            x1: sx1,
            y1: sy1,
            x2: sx2,
            y2: sy2,
            stroke: strand.stroke_style.clone(),
            color: strand.color,
            border_style: resolved.paint_style,
        });
    }
}

/// Emit all table borders using the topological [`BorderJunctionGraph`] L/T/Cross-junction
/// miter solver (plus diagonals and center lines).
///
/// - When `table.cell_spacing == 0`, builds a full [`BorderJunctionGraph`] and emits every
///   horizontal and vertical border strand with exact corner miters, flush T-junctions, and
///   clean `+` cross-junctions.
/// - When `table.cell_spacing > 0`, emits each inset cell box and outer frame with exact
///   per-strand L-corner miters (so double/triple cell frames never produce overlapping corners).
pub fn emit_table_borders_with_junctions<F>(
    table: &PositionedTable,
    origin_x: f64,
    origin_y: f64,
    resolve_border_fill: F,
    table_border_fill: Option<&RichBorderFill>,
) -> Vec<PaintCommand>
where
    F: Fn(u16) -> RichBorderFill,
{
    let mut cmds = Vec::new();
    let nrows = table.grid.row_count;
    let ncols = table.grid.col_count;
    if nrows == 0 || ncols == 0 {
        return cmds;
    }

    let cell_bfs: Vec<RichBorderFill> = table
        .grid
        .cells
        .iter()
        .map(|c| resolve_border_fill(c.border_fill_id))
        .collect();

    if table.cell_spacing > JUNCTION_EPS {
        if let Some(tbf) = table_border_fill {
            let tr = RectPx {
                x: origin_x,
                y: origin_y,
                width: table.total_width,
                height: table.total_height,
            };
            emit_rect_four_borders_mitered(tr, tbf, &mut cmds);
        }
        for cell in &table.grid.cells {
            let r = offset_rect(table.cell_rects[cell.cell_index], origin_x, origin_y);
            emit_rect_four_borders_mitered(r, &cell_bfs[cell.cell_index], &mut cmds);
        }
    } else {
        let graph = BorderJunctionGraph::build(table, &cell_bfs, table_border_fill);

        // 1. Horizontal segments with exact per-strand junction trims.
        for r in 0..=nrows {
            let y = origin_y
                + if r < nrows {
                    table.row_ys[r]
                } else {
                    table.total_height
                };
            for c in 0..ncols {
                let Some(edge) = graph.cache.h_edge(r, c).filter(|e| e.visible) else {
                    continue;
                };
                let x1 = origin_x + table.col_xs[c];
                let x2 = x1 + table.col_widths[c];
                let trims = graph.horizontal_edge_trims(r, c);
                emit_trimmed_edge_commands(x1, y, x2, y, true, edge, &trims, &mut cmds);
            }
        }

        // 2. Vertical segments with exact per-strand junction trims.
        for c in 0..=ncols {
            let x = origin_x
                + if c < ncols {
                    table.col_xs[c]
                } else {
                    table.total_width
                };
            for r in 0..nrows {
                let Some(edge) = graph.cache.v_edge(r, c).filter(|e| e.visible) else {
                    continue;
                };
                let y1 = origin_y + table.row_ys[r];
                let y2 = y1 + table.row_heights[r];
                let trims = graph.vertical_edge_trims(r, c);
                emit_trimmed_edge_commands(x, y1, x, y2, false, edge, &trims, &mut cmds);
            }
        }
    }

    // 3. Cell diagonals, anti-diagonals, and center lines.
    for cell in &table.grid.cells {
        let bf = &cell_bfs[cell.cell_index];
        let slash = if cell.diagonal_slash.is_active() {
            cell.diagonal_slash
        } else {
            bf.slash_diagonal
        };
        let backslash = if cell.diagonal_backslash.is_active() {
            cell.diagonal_backslash
        } else {
            bf.backslash_diagonal
        };
        let diag_edge = cell.diagonal_edge.unwrap_or(bf.diagonal_edge);
        if slash.is_active() || backslash.is_active() || bf.center_line != CenterLineKind::None {
            let r = offset_rect(table.cell_rects[cell.cell_index], origin_x, origin_y);
            emit_cell_diagonals(r, slash, backslash, bf.center_line, diag_edge, &mut cmds);
        }
    }

    cmds
}

/// Emit a standalone 4-edge box (separated cell or outer table frame) with exact per-strand
/// L-corner mitering at all 4 corners.
pub fn emit_rect_four_borders_mitered(
    rect: RectPx,
    bf: &RichBorderFill,
    out: &mut Vec<PaintCommand>,
) {
    let top = ResolvedGridEdge::from_edge(bf.top, false);
    let bottom = ResolvedGridEdge::from_edge(bf.bottom, true);
    let left = ResolvedGridEdge::from_edge(bf.left, false);
    let right = ResolvedGridEdge::from_edge(bf.right, true);

    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.x + rect.width;
    let y1 = rect.y + rect.height;

    if top.visible {
        let s = if left.visible {
            compute_l_corner_deltas(&top, &left, 1.0, 1.0)
        } else {
            vec![0.0; top.strands.len()]
        };
        let e = if right.visible {
            compute_l_corner_deltas(&top, &right, -1.0, 1.0)
        } else {
            vec![0.0; top.strands.len()]
        };
        let trims: Vec<_> = s
            .into_iter()
            .zip(e)
            .map(|(start_delta, end_delta)| StrandEndpointTrim {
                start_delta,
                end_delta,
            })
            .collect();
        emit_trimmed_edge_commands(x0, y0, x1, y0, true, &top, &trims, out);
    }

    if bottom.visible {
        let s = if left.visible {
            compute_l_corner_deltas(&bottom, &left, 1.0, -1.0)
        } else {
            vec![0.0; bottom.strands.len()]
        };
        let e = if right.visible {
            compute_l_corner_deltas(&bottom, &right, -1.0, -1.0)
        } else {
            vec![0.0; bottom.strands.len()]
        };
        let trims: Vec<_> = s
            .into_iter()
            .zip(e)
            .map(|(start_delta, end_delta)| StrandEndpointTrim {
                start_delta,
                end_delta,
            })
            .collect();
        emit_trimmed_edge_commands(x0, y1, x1, y1, true, &bottom, &trims, out);
    }

    if left.visible {
        let s = if top.visible {
            compute_l_corner_deltas(&left, &top, 1.0, 1.0)
        } else {
            vec![0.0; left.strands.len()]
        };
        let e = if bottom.visible {
            compute_l_corner_deltas(&left, &bottom, -1.0, 1.0)
        } else {
            vec![0.0; left.strands.len()]
        };
        let trims: Vec<_> = s
            .into_iter()
            .zip(e)
            .map(|(start_delta, end_delta)| StrandEndpointTrim {
                start_delta,
                end_delta,
            })
            .collect();
        emit_trimmed_edge_commands(x0, y0, x0, y1, false, &left, &trims, out);
    }

    if right.visible {
        let s = if top.visible {
            compute_l_corner_deltas(&right, &top, 1.0, -1.0)
        } else {
            vec![0.0; right.strands.len()]
        };
        let e = if bottom.visible {
            compute_l_corner_deltas(&right, &bottom, -1.0, -1.0)
        } else {
            vec![0.0; right.strands.len()]
        };
        let trims: Vec<_> = s
            .into_iter()
            .zip(e)
            .map(|(start_delta, end_delta)| StrandEndpointTrim {
                start_delta,
                end_delta,
            })
            .collect();
        emit_trimmed_edge_commands(x1, y0, x1, y1, false, &right, &trims, out);
    }
}

const fn offset_rect(rect: RectPx, dx: f64, dy: f64) -> RectPx {
    RectPx {
        x: rect.x + dx,
        y: rect.y + dy,
        width: rect.width,
        height: rect.height,
    }
}
