//! Complete HWP `CELLZONELIST` rectangular region style overlay resolver.
//!
//! Resolves Hancom `TableZone` (`<hp:cellzoneList>` / HWP 5.0 `TABLE` v5.0.1.0+)
//! multi-cell rectangular `BorderFill` overlays with:
//! - Deterministic `(z_priority, declaration_order)` stacking (higher priority wins; ties favor later zone)
//! - Exact edge-only outer-perimeter vs interior-grid border application (`OuterOnly`, `InnerOnly`,
//!   `OuterAndInner`, `FillOnly`, `All`)
//! - Safe normalized bounds clamping & merged-cell intersection handling
//! - Direct Paint IR v2 table rendering integration (`emit_zone_overlaid_table_paint`).

use crate::model::fills::{BorderLineStyle, FillBrush, RichBorderEdge, RichBorderFill};
use crate::model::table::TableZone;
use crate::paint::PaintCommand;
use crate::renderer::table_layout::borders::emit_table_borders;
use crate::renderer::table_layout::fills::{ResolvedImageFillAsset, emit_table_fills};
use crate::renderer::table_layout::grid::{GridCellEntry, TableGrid};
use crate::renderer::table_layout::sizing::PositionedTable;
use serde::{Deserialize, Serialize};

/// Controls which borders and fills of a `CellZoneOverlay` are applied to covered cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ZoneBorderScope {
    /// Apply zone borders ONLY along the outer rectangular perimeter of the zone
    /// (interior edges inside the zone remain untouched) and apply zone fill if present.
    OuterOnly,
    /// Apply zone borders ONLY along interior edges strictly inside the zone rectangle
    /// (outer perimeter edges remain untouched) and apply zone fill if present.
    InnerOnly,
    /// Apply outer borders on the zone perimeter AND inner borders on interior edges,
    /// without overriding the cell fill.
    BordersOnly,
    /// Apply ONLY the zone's fill brush (leaves all cell borders intact).
    FillOnly,
    /// Apply zone fill + outer perimeter borders + interior grid borders.
    #[default]
    OuterAndInner,
}

/// Normalized inclusive rectangular zone overlay with explicit `z_priority`, border scope,
/// and optional dedicated interior border strokes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellZoneOverlay {
    pub start_row: usize,
    pub start_col: usize,
    pub end_row: usize,
    pub end_col: usize,
    /// Referenced `BorderFill` id (used when `inline_border_fill` is `None`).
    pub border_fill_id: u16,
    /// Optional inline `RichBorderFill` override (bypasses `border_fill_id` lookup when `Some`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_border_fill: Option<RichBorderFill>,
    /// Stacking priority; higher values override lower values. Equal values follow declaration order.
    pub z_priority: i32,
    /// Controls outer-perimeter vs interior-edge vs fill-only application.
    pub scope: ZoneBorderScope,
    /// Optional dedicated horizontal interior border (used for interior H edges when `Some`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_horizontal: Option<RichBorderEdge>,
    /// Optional dedicated vertical interior border (used for interior V edges when `Some`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_vertical: Option<RichBorderEdge>,
    /// When `true`, `BorderLineStyle::None` edges on the zone actively erase underlying borders;
    /// when `false`, `None` edges are treated as transparent pass-throughs.
    pub overwrite_with_none: bool,
}

impl CellZoneOverlay {
    /// Promote a Hancom model [`TableZone`] into a [`CellZoneOverlay`] with default `OuterAndInner`
    /// scope and `z_priority = 0` (preserving declaration order).
    pub fn from_table_zone(zone: TableZone, z_priority: i32, scope: ZoneBorderScope) -> Self {
        let (r0, r1) = if zone.start_row <= zone.end_row {
            (usize::from(zone.start_row), usize::from(zone.end_row))
        } else {
            (usize::from(zone.end_row), usize::from(zone.start_row))
        };
        let (c0, c1) = if zone.start_col <= zone.end_col {
            (usize::from(zone.start_col), usize::from(zone.end_col))
        } else {
            (usize::from(zone.end_col), usize::from(zone.start_col))
        };
        Self {
            start_row: r0,
            start_col: c0,
            end_row: r1,
            end_col: c1,
            border_fill_id: zone.border_fill_id,
            inline_border_fill: None,
            z_priority,
            scope,
            inner_horizontal: None,
            inner_vertical: None,
            overwrite_with_none: false,
        }
    }

    /// Construct a zone overlay directly from inclusive bounds `(start_row..=end_row, start_col..=end_col)`.
    pub fn new(
        start_row: usize,
        start_col: usize,
        end_row: usize,
        end_col: usize,
        border_fill_id: u16,
    ) -> Self {
        Self {
            start_row: start_row.min(end_row),
            start_col: start_col.min(end_col),
            end_row: start_row.max(end_row),
            end_col: start_col.max(end_col),
            border_fill_id,
            inline_border_fill: None,
            z_priority: 0,
            scope: ZoneBorderScope::OuterAndInner,
            inner_horizontal: None,
            inner_vertical: None,
            overwrite_with_none: false,
        }
    }

    pub fn with_priority(mut self, z_priority: i32) -> Self {
        self.z_priority = z_priority;
        self
    }

    pub fn with_scope(mut self, scope: ZoneBorderScope) -> Self {
        self.scope = scope;
        self
    }

    pub fn with_inline_border_fill(mut self, bf: RichBorderFill) -> Self {
        self.inline_border_fill = Some(bf);
        self
    }

    pub fn with_inner_borders(
        mut self,
        horizontal: Option<RichBorderEdge>,
        vertical: Option<RichBorderEdge>,
    ) -> Self {
        self.inner_horizontal = horizontal;
        self.inner_vertical = vertical;
        self
    }

    pub fn with_overwrite_none(mut self, overwrite: bool) -> Self {
        self.overwrite_with_none = overwrite;
        self
    }

    /// Clamp inclusive zone bounds against a `row_count × col_count` table.
    /// Returns `None` if the table is empty or the zone starts entirely out of bounds.
    pub fn clamped_bounds(
        &self,
        row_count: usize,
        col_count: usize,
    ) -> Option<(usize, usize, usize, usize)> {
        if row_count == 0 || col_count == 0 {
            return None;
        }
        let r0 = self.start_row.min(self.end_row);
        let r1 = self.start_row.max(self.end_row);
        let c0 = self.start_col.min(self.end_col);
        let c1 = self.start_col.max(self.end_col);
        if r0 >= row_count || c0 >= col_count {
            return None;
        }
        Some((r0, r1.min(row_count - 1), c0, c1.min(col_count - 1)))
    }
}

/// Which sides of a cell intersect a zone's outer perimeter vs interior edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ZoneCellEdgeClassification {
    pub intersects: bool,
    pub outer_top: bool,
    pub outer_bottom: bool,
    pub outer_left: bool,
    pub outer_right: bool,
    pub inner_top: bool,
    pub inner_bottom: bool,
    pub inner_left: bool,
    pub inner_right: bool,
}

/// Classify a cell spanning `[cell_r0..cell_r1) × [cell_c0..cell_c1)` against an inclusive
/// zone `[zr0..=zr1] × [zc0..=zc1]`.
#[allow(clippy::too_many_arguments)]
pub fn classify_cell_in_zone(
    cell_r0: usize,
    cell_r1_excl: usize,
    cell_c0: usize,
    cell_c1_excl: usize,
    zr0: usize,
    zr1_incl: usize,
    zc0: usize,
    zc1_incl: usize,
) -> ZoneCellEdgeClassification {
    if cell_r0 >= cell_r1_excl || cell_c0 >= cell_c1_excl {
        return ZoneCellEdgeClassification::default();
    }
    let cr_last = cell_r1_excl - 1;
    let cc_last = cell_c1_excl - 1;

    // Disjoint check against inclusive zone rectangle.
    if cr_last < zr0 || cell_r0 > zr1_incl || cc_last < zc0 || cell_c0 > zc1_incl {
        return ZoneCellEdgeClassification::default();
    }

    ZoneCellEdgeClassification {
        intersects: true,
        outer_top: cell_r0 == zr0,
        outer_bottom: cr_last == zr1_incl,
        outer_left: cell_c0 == zc0,
        outer_right: cc_last == zc1_incl,
        inner_top: cell_r0 > zr0 && cell_r0 <= zr1_incl,
        inner_bottom: cr_last >= zr0 && cr_last < zr1_incl,
        inner_left: cell_c0 > zc0 && cell_c0 <= zc1_incl,
        inner_right: cc_last >= zc0 && cc_last < zc1_incl,
    }
}

/// Resolved cell output after applying all covering `CELLZONELIST` overlays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedZoneCell {
    pub cell_index: usize,
    pub border_fill: RichBorderFill,
    /// Indices of covering zones (into the original input slice) in applied z-stack order.
    pub applied_zone_indices: Vec<usize>,
}

fn should_apply_edge(edge: RichBorderEdge, overwrite_with_none: bool) -> bool {
    overwrite_with_none || (edge.style != BorderLineStyle::None && edge.width.raw() > 0)
}

fn apply_zone_to_border_fill(
    dst: &mut RichBorderFill,
    zone: &CellZoneOverlay,
    zone_bf: &RichBorderFill,
    cls: ZoneCellEdgeClassification,
) {
    if !cls.intersects {
        return;
    }

    // 1. Background fill override (for scopes that include fills).
    let apply_fill = matches!(
        zone.scope,
        ZoneBorderScope::OuterOnly
            | ZoneBorderScope::InnerOnly
            | ZoneBorderScope::FillOnly
            | ZoneBorderScope::OuterAndInner
    );
    if apply_fill && (!matches!(zone_bf.fill, FillBrush::None) || zone.overwrite_with_none) {
        dst.fill = zone_bf.fill.clone();
    }

    if zone.scope == ZoneBorderScope::FillOnly {
        return;
    }

    let apply_outer = matches!(
        zone.scope,
        ZoneBorderScope::OuterOnly | ZoneBorderScope::BordersOnly | ZoneBorderScope::OuterAndInner
    );
    let apply_inner = matches!(
        zone.scope,
        ZoneBorderScope::InnerOnly | ZoneBorderScope::BordersOnly | ZoneBorderScope::OuterAndInner
    );

    // 2. Outer perimeter borders.
    if apply_outer {
        if cls.outer_top && should_apply_edge(zone_bf.top, zone.overwrite_with_none) {
            dst.top = zone_bf.top;
        }
        if cls.outer_bottom && should_apply_edge(zone_bf.bottom, zone.overwrite_with_none) {
            dst.bottom = zone_bf.bottom;
        }
        if cls.outer_left && should_apply_edge(zone_bf.left, zone.overwrite_with_none) {
            dst.left = zone_bf.left;
        }
        if cls.outer_right && should_apply_edge(zone_bf.right, zone.overwrite_with_none) {
            dst.right = zone_bf.right;
        }
    }

    // 3. Interior grid borders inside the zone rectangle.
    if apply_inner {
        let ih_top = zone.inner_horizontal.unwrap_or(zone_bf.top);
        let ih_bot = zone.inner_horizontal.unwrap_or(zone_bf.bottom);
        let iv_left = zone.inner_vertical.unwrap_or(zone_bf.left);
        let iv_right = zone.inner_vertical.unwrap_or(zone_bf.right);

        if cls.inner_top && should_apply_edge(ih_top, zone.overwrite_with_none) {
            dst.top = ih_top;
        }
        if cls.inner_bottom && should_apply_edge(ih_bot, zone.overwrite_with_none) {
            dst.bottom = ih_bot;
        }
        if cls.inner_left && should_apply_edge(iv_left, zone.overwrite_with_none) {
            dst.left = iv_left;
        }
        if cls.inner_right && should_apply_edge(iv_right, zone.overwrite_with_none) {
            dst.right = iv_right;
        }
    }

    // 4. Preserve diagonal / 3D / shadow flags if explicitly enabled on the zone BorderFill.
    if zone_bf.three_d {
        dst.three_d = true;
    }
    if zone_bf.shadow {
        dst.shadow = true;
    }
    if zone_bf.slash_diagonal.is_active() {
        dst.slash_diagonal = zone_bf.slash_diagonal;
    }
    if zone_bf.backslash_diagonal.is_active() {
        dst.backslash_diagonal = zone_bf.backslash_diagonal;
    }
}

/// Resolve all `CellZoneOverlay`s over a [`TableGrid`], returning one [`ResolvedZoneCell`] per
/// cell in `grid.cells` (preserving `GridCellEntry::cell_index` order).
///
/// Zones are applied in ascending `(z_priority, declaration_order)` so higher-priority (and later)
/// zones override lower-priority (and earlier) zones deterministically.
pub fn resolve_table_zones<F>(
    grid: &TableGrid,
    zones: &[CellZoneOverlay],
    resolve_border_fill: F,
) -> Vec<ResolvedZoneCell>
where
    F: Fn(u16) -> RichBorderFill,
{
    resolve_table_zones_with_base(grid, zones, &resolve_border_fill, |cell| {
        resolve_border_fill(cell.border_fill_id)
    })
}

/// Resolve `CellZoneOverlay`s on top of custom base per-cell [`RichBorderFill`]s (e.g. produced
/// by [`crate::renderer::table_layout::pro::styles::resolve_grid_styles`]).
pub fn resolve_table_zones_with_base<FZone, FBase>(
    grid: &TableGrid,
    zones: &[CellZoneOverlay],
    resolve_zone_bf: FZone,
    base_cell_bf: FBase,
) -> Vec<ResolvedZoneCell>
where
    FZone: Fn(u16) -> RichBorderFill,
    FBase: Fn(&GridCellEntry) -> RichBorderFill,
{
    type PreparedZone<'a> = (
        usize,
        (usize, usize, usize, usize),
        &'a CellZoneOverlay,
        RichBorderFill,
    );

    // Prepare z-sorted active zones with pre-clamped bounds and resolved BorderFills.
    let mut prepared: Vec<PreparedZone<'_>> = zones
        .iter()
        .enumerate()
        .filter_map(|(orig_idx, z)| {
            let bounds = z.clamped_bounds(grid.row_count, grid.col_count)?;
            let bf = z
                .inline_border_fill
                .clone()
                .unwrap_or_else(|| resolve_zone_bf(z.border_fill_id));
            Some((orig_idx, bounds, z, bf))
        })
        .collect();

    prepared.sort_by_key(|(orig_idx, _, z, _)| (z.z_priority, *orig_idx));

    grid.cells
        .iter()
        .map(|cell| {
            let mut merged = base_cell_bf(cell);
            let mut applied = Vec::new();
            for &(orig_idx, (zr0, zr1, zc0, zc1), zone, ref zbf) in &prepared {
                let cls = classify_cell_in_zone(
                    cell.origin_row,
                    cell.end_row(),
                    cell.origin_col,
                    cell.end_col(),
                    zr0,
                    zr1,
                    zc0,
                    zc1,
                );
                if cls.intersects {
                    apply_zone_to_border_fill(&mut merged, zone, zbf, cls);
                    applied.push(orig_idx);
                }
            }
            ResolvedZoneCell {
                cell_index: cell.cell_index,
                border_fill: merged,
                applied_zone_indices: applied,
            }
        })
        .collect()
}

/// Convenience converter turning raw Hancom [`TableZone`] records into [`CellZoneOverlay`]s.
pub fn overlays_from_model_zones(
    zones: &[TableZone],
    scope: ZoneBorderScope,
) -> Vec<CellZoneOverlay> {
    zones
        .iter()
        .enumerate()
        .map(|(idx, &z)| CellZoneOverlay::from_table_zone(z, idx as i32, scope))
        .collect()
}

/// Emit complete Paint IR v2 commands (background fills followed by junction-mitered borders)
/// for a [`PositionedTable`] with `CELLZONELIST` zone overlays applied.
pub fn emit_zone_overlaid_table_paint<FBf, FImg>(
    table: &PositionedTable,
    origin_x: f64,
    origin_y: f64,
    zones: &[CellZoneOverlay],
    resolve_border_fill: FBf,
    table_border_fill: Option<&RichBorderFill>,
    resolve_image: FImg,
) -> Vec<PaintCommand>
where
    FBf: Fn(u16) -> RichBorderFill,
    FImg: Fn(u16) -> Option<ResolvedImageFillAsset>,
{
    // Build a temporary positioned view whose per-cell `border_fill_id` encodes cell_index
    // so we can reuse the full existing `emit_table_fills` and `emit_table_borders` engines.
    let resolved = resolve_table_zones(&table.grid, zones, &resolve_border_fill);
    let mut patched = table.clone();
    for (idx, cell) in patched.grid.cells.iter_mut().enumerate() {
        // Store 1-based synthetic id (`idx + 1`) clamped to u16; fallback to original for > 65534 cells.
        if let Ok(synth_id) = u16::try_from(idx + 1) {
            cell.border_fill_id = synth_id;
        }
    }

    let lookup = |synth_id: u16| -> RichBorderFill {
        let idx = usize::from(synth_id).saturating_sub(1);
        resolved
            .get(idx)
            .map(|r| r.border_fill.clone())
            .unwrap_or_else(|| resolve_border_fill(synth_id))
    };

    let mut cmds = emit_table_fills(
        &patched,
        origin_x,
        origin_y,
        lookup,
        table_border_fill,
        resolve_image,
    );
    cmds.extend(emit_table_borders(
        &patched,
        origin_x,
        origin_y,
        lookup,
        table_border_fill,
    ));
    cmds
}
