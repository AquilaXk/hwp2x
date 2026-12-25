//! Interactive Horizontal/Vertical Ruler, Table Border Resize Handles & Drag-and-Drop
//! Paragraph / Table-Row Reordering Geometry Controller.
//!
//! Features:
//! - Horizontal & vertical ruler ticks, margin handles, first-line / hanging / left / right
//!   paragraph indents, and tab-stop add / move / vertical tear-off delete with snap-to-grid.
//! - Interactive table column-border & row-border drag resizing (`ProportionalSplit`,
//!   `RippleRight`, `UniformRight`) with strict minimum-cell clamping and `col_span`/`row_span`
//!   integrity.
//! - Drag-and-drop paragraph and table-row reordering with live [`DropIndicatorLine`] coordinates,
//!   merged-row split protection, and single-transaction atomic Undo commits into [`DocumentCore`].
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time` (WASM-safe deterministic geometry).

use crate::document_core::DocumentCore;
use crate::document_core::editor::commit_editor_mutation;
use crate::document_core::editor::cursor::{NodePath, resolve_paragraph, resolve_paragraph_mut};
use crate::document_core::editor::ime::dirty_region_for_path;
use crate::document_core::editor::render_queries::TableBorderAxis;
use crate::document_core::editor::selection::{CellOwnershipGrid, TableAddress};
use crate::document_core::layout_cache::DirtyRegion;
use crate::error::{Hwp2xError, Result};
use crate::model::{
    BorderLineKind, DocInfo, Document, ParaShape, TabAlign, TabDef, TabStop, Table,
};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};

/// Minimum allowed table column width (5.0 mm ≈ 1,417 HWPUNIT).
pub const MIN_CELL_WIDTH_HU: i32 = 1_417;

/// Minimum allowed table row height (4.0 mm ≈ 1,134 HWPUNIT).
pub const MIN_CELL_HEIGHT_HU: i32 = 1_134;

/// Minimum usable page content width (25.0 mm ≈ 7,087 HWPUNIT).
pub const MIN_CONTENT_WIDTH_HU: i32 = 7_087;

/// Minimum usable page content height (25.0 mm ≈ 7,087 HWPUNIT).
pub const MIN_CONTENT_HEIGHT_HU: i32 = 7_087;

/// Default snap-to-grid increment (2.5 mm ≈ 709 HWPUNIT, matching Hancom 2.5mm ruler step).
pub const DEFAULT_SNAP_GRID_HU: i32 = 709;

/// Default vertical drag distance (CSS px) to tear a tab stop off the horizontal ruler.
pub const DEFAULT_TAB_TEAR_OFF_PX: f64 = 22.0;

// ---------------------------------------------------------------------------
// Units & Snap-to-Grid Engine
// ---------------------------------------------------------------------------

/// Display unit for horizontal and vertical ruler scale labels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RulerUnit {
    #[default]
    Millimeters,
    Centimeters,
    Inches,
    Points,
    HwpUnits,
}

impl RulerUnit {
    /// Major tick interval in HWPUNIT (`10 mm`, `1 cm`, `1 inch`, `36 pt`, or `3600 hu`).
    pub fn major_step_hu(self) -> i32 {
        match self {
            Self::Millimeters | Self::Centimeters => HwpUnit::from_mm(10.0).raw(),
            Self::Inches => HwpUnit::from_inches(1.0).raw(),
            Self::Points => HwpUnit::from_pt(36.0).raw(),
            Self::HwpUnits => 3_600,
        }
    }

    /// Number of subdivisions between two major ticks.
    pub const fn subdivisions(self) -> u32 {
        match self {
            Self::Millimeters | Self::Centimeters => 5, // 2 mm minor ticks
            Self::Inches => 8,                          // 1/8 inch minor ticks
            Self::Points => 4,                          // 9 pt minor ticks
            Self::HwpUnits => 4,
        }
    }

    /// Format a major tick offset (relative to content origin) in this unit.
    pub fn format_major_label(self, offset_hu: i32) -> String {
        let u = HwpUnit::new(offset_hu);
        match self {
            Self::Millimeters => format!("{}", u.to_mm().round() as i32),
            Self::Centimeters => format!("{}", (u.to_mm() / 10.0).round() as i32),
            Self::Inches => format!("{}", u.to_inches().round() as i32),
            Self::Points => format!("{}", u.to_pt().round() as i32),
            Self::HwpUnits => format!("{offset_hu}"),
        }
    }
}

/// Magnetic snap-to-grid and guide-line configuration for ruler and table drags.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapConfig {
    pub enabled: bool,
    pub grid_step_hu: i32,
    pub magnetic_threshold_hu: i32,
    pub snap_to_margins: bool,
    pub snap_to_tab_stops: bool,
    pub tear_off_threshold_px: f64,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            grid_step_hu: DEFAULT_SNAP_GRID_HU,
            magnetic_threshold_hu: 250,
            snap_to_margins: true,
            snap_to_tab_stops: true,
            tear_off_threshold_px: DEFAULT_TAB_TEAR_OFF_PX,
        }
    }
}

/// Snap `raw_hu` against magnetic `anchors` first, then the regular grid `config.grid_step_hu`.
/// When `bypass_snap` is `true` (e.g., holding `Alt`), returns `raw_hu` verbatim.
pub fn snap_hwp_unit(raw_hu: i32, config: &SnapConfig, anchors: &[i32], bypass_snap: bool) -> i32 {
    if bypass_snap || !config.enabled {
        return raw_hu;
    }
    let threshold = config.magnetic_threshold_hu.max(0);
    let mut best_anchor: Option<(i32, i32)> = None;
    for &a in anchors {
        let dist = (raw_hu - a).abs();
        if dist <= threshold && best_anchor.is_none_or(|(_, d)| dist < d) {
            best_anchor = Some((a, dist));
        }
    }
    if let Some((snapped, _)) = best_anchor {
        return snapped;
    }
    let step = config.grid_step_hu.max(1);
    let rounded = (f64::from(raw_hu) / f64::from(step)).round() as i32;
    rounded.saturating_mul(step)
}

#[inline]
fn hu_to_zoomed_px(hu: i32, zoom: f64) -> f64 {
    HwpUnit::new(hu).to_px() * zoom.max(0.05)
}

#[inline]
fn zoomed_px_to_hu(px: f64, zoom: f64) -> i32 {
    HwpUnit::from_px(px / zoom.max(0.05)).raw()
}

// ---------------------------------------------------------------------------
// Horizontal & Vertical Ruler Geometry & Interactive Drag State
// ---------------------------------------------------------------------------

/// Single graduated tick mark along a horizontal or vertical ruler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulerTick {
    /// Coordinate relative to page origin (0 = left/top edge of page).
    pub page_pos_hu: i32,
    /// Coordinate relative to content origin (0 = left/top margin boundary).
    pub content_pos_hu: i32,
    pub pos_px: f64,
    pub is_major: bool,
    pub label: Option<String>,
}

/// Interactive tab-stop marker on the horizontal ruler.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulerTabStopHandle {
    pub index: usize,
    /// Position relative to paragraph content origin (in HWPUNIT).
    pub position_hu: i32,
    /// Zoomed page-space X coordinate in CSS pixels.
    pub x_px: f64,
    pub align: TabAlign,
    pub leader: BorderLineKind,
    pub is_dragging: bool,
    pub marked_for_removal: bool,
}

/// Complete horizontal ruler geometry for the active page & paragraph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HorizontalRulerGeometry {
    pub section_idx: usize,
    pub unit: RulerUnit,
    pub zoom_scale: f64,
    pub page_width_hu: i32,
    pub page_width_px: f64,
    pub page_margin_left_hu: i32,
    pub page_margin_right_hu: i32,
    pub content_left_px: f64,
    pub content_right_px: f64,
    pub content_width_hu: i32,
    /// Paragraph left margin relative to content left edge (`ParaShape.margin_left`).
    pub para_left_margin_hu: i32,
    /// Paragraph right margin inset relative to content right edge (`ParaShape.margin_right`).
    pub para_right_margin_hu: i32,
    /// Paragraph first-line/hanging indent (`ParaShape.indent`: >0 first-line, <0 hanging).
    pub para_indent_hu: i32,
    /// Visual handle positions in page-space HWPUNIT and CSS px:
    /// - `first_line_handle_hu`: top triangle marker (first-line start X)
    /// - `hanging_handle_hu`: bottom triangle marker (wrapped-lines start X)
    /// - `right_indent_handle_hu`: right triangle marker (paragraph right boundary X)
    pub first_line_handle_hu: i32,
    pub first_line_handle_px: f64,
    pub hanging_handle_hu: i32,
    pub hanging_handle_px: f64,
    pub right_indent_handle_hu: i32,
    pub right_indent_handle_px: f64,
    pub tab_stops: Vec<RulerTabStopHandle>,
    pub ticks: Vec<RulerTick>,
}

/// Complete vertical ruler geometry for the active page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerticalRulerGeometry {
    pub section_idx: usize,
    pub unit: RulerUnit,
    pub zoom_scale: f64,
    pub page_height_hu: i32,
    pub page_height_px: f64,
    pub page_margin_top_hu: i32,
    pub page_margin_bottom_hu: i32,
    pub header_margin_hu: i32,
    pub footer_margin_hu: i32,
    pub content_top_px: f64,
    pub content_bottom_px: f64,
    pub ticks: Vec<RulerTick>,
}

/// Which interactive handle on the horizontal/vertical ruler is being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RulerHandleKind {
    PageMarginLeft,
    PageMarginRight,
    PageMarginTop,
    PageMarginBottom,
    HeaderMargin,
    FooterMargin,
    /// Top triangle: adjusts first-line indent (`ParaShape.indent`) without moving hanging line.
    FirstLineIndent,
    /// Bottom triangle: adjusts hanging indent (`ParaShape.margin_left` + inverse `indent`).
    HangingIndent,
    /// Bottom rectangle: shifts `ParaShape.margin_left` while preserving `ParaShape.indent`.
    LeftIndentBoth,
    /// Right triangle: adjusts `ParaShape.margin_right`.
    RightIndent,
    /// Dragging an existing tab stop (horizontal move, or vertical tear-off to remove).
    TabStop {
        index: usize,
    },
}

/// Live preview values emitted during an active ruler drag before commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulerDragPreview {
    pub handle: RulerHandleKind,
    pub guide_line_px: f64,
    pub snapped_value_hu: i32,
    pub delta_hu: i32,
    pub marked_for_removal: bool,
    pub tooltip: String,
}

#[derive(Debug, Clone)]
struct ActiveRulerDrag {
    handle: RulerHandleKind,
    section_idx: usize,
    target_path: NodePath,
    zoom_scale: f64,
    start_pointer_primary_px: f64,
    start_pointer_cross_px: f64,
    page_width_hu: i32,
    page_height_hu: i32,
    page_margin_left_hu: i32,
    page_margin_right_hu: i32,
    page_margin_top_hu: i32,
    page_margin_bottom_hu: i32,
    header_margin_hu: i32,
    footer_margin_hu: i32,
    initial_para_left_hu: i32,
    initial_para_right_hu: i32,
    initial_para_indent_hu: i32,
    initial_tab_stops: Vec<TabStop>,
    current_value_hu: i32,
    current_second_value_hu: i32,
    marked_for_removal: bool,
}

/// Stateful horizontal & vertical ruler geometry and drag controller.
#[derive(Debug, Clone)]
pub struct RulerController {
    pub unit: RulerUnit,
    pub snap: SnapConfig,
    pub default_new_tab_align: TabAlign,
    pub default_new_tab_leader: BorderLineKind,
    active_drag: Option<ActiveRulerDrag>,
}

impl Default for RulerController {
    fn default() -> Self {
        Self::new()
    }
}

impl RulerController {
    pub fn new() -> Self {
        Self {
            unit: RulerUnit::Millimeters,
            snap: SnapConfig::default(),
            default_new_tab_align: TabAlign::Left,
            default_new_tab_leader: BorderLineKind::None,
            active_drag: None,
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.active_drag.is_some()
    }

    pub fn cancel_drag(&mut self) {
        self.active_drag = None;
    }

    /// Compute horizontal ruler geometry for `target_path` at `zoom_scale`.
    pub fn horizontal_geometry(
        &self,
        doc: &Document,
        target_path: &NodePath,
        zoom_scale: f64,
    ) -> HorizontalRulerGeometry {
        let zoom = zoom_scale.max(0.05);
        let section_idx = target_path
            .section_index()
            .min(doc.sections.len().saturating_sub(1));
        let page_def = doc
            .sections
            .get(section_idx)
            .map(|s| s.page_def)
            .unwrap_or_default();

        let page_width_hu = page_def.effective_width().raw().max(MIN_CONTENT_WIDTH_HU);
        let mut margin_left = page_def.margins.left.raw();
        let mut margin_right = page_def.margins.right.raw();

        let para = resolve_paragraph(doc, target_path);
        let ps = para.map_or_else(ParaShape::default, |p| {
            doc.doc_info.para_shape(p.para_shape_id)
        });
        let mut para_left = ps.margin_left.raw();
        let mut para_right = ps.margin_right.raw();
        let mut para_indent = ps.indent.raw();

        let tab_def = doc
            .doc_info
            .tab_defs
            .iter()
            .find(|td| td.id == ps.tab_def_id)
            .or_else(|| doc.doc_info.tab_defs.first())
            .cloned()
            .unwrap_or_default();
        let mut stops = tab_def.stops;

        // Overlay active live drag preview onto geometry so the UI smoothly tracks pointer motion.
        let mut dragged_tab_idx: Option<(usize, bool)> = None;
        if let Some(drag) = &self.active_drag {
            match drag.handle {
                RulerHandleKind::PageMarginLeft => margin_left = drag.current_value_hu,
                RulerHandleKind::PageMarginRight => margin_right = drag.current_value_hu,
                RulerHandleKind::FirstLineIndent => para_indent = drag.current_value_hu,
                RulerHandleKind::HangingIndent => {
                    para_left = drag.current_value_hu;
                    para_indent = drag.current_second_value_hu;
                }
                RulerHandleKind::LeftIndentBoth => para_left = drag.current_value_hu,
                RulerHandleKind::RightIndent => para_right = drag.current_value_hu,
                RulerHandleKind::TabStop { index } => {
                    if let Some(s) = stops.get_mut(index) {
                        s.position = HwpUnit::new(drag.current_value_hu);
                    }
                    dragged_tab_idx = Some((index, drag.marked_for_removal));
                }
                _ => {}
            }
        }

        let content_width_hu =
            (page_width_hu - margin_left - margin_right).max(MIN_CONTENT_WIDTH_HU);
        let content_right_hu = margin_left + content_width_hu;

        // Compute HWP indent handle positions in page-space HWPUNIT:
        // - Hanging/body line starts at `margin_left + para_left` (when indent >= 0) or
        //   `margin_left + para_left + |indent|` (when indent < 0, since HWP hanging shifts subsequent lines).
        //   Wait: in HWP `ParaShape`, `margin_left` is the paragraph left indent; positive `indent`
        //   indents line 1 rightward (`para_left + indent`), negative `indent` outdents line 1 leftward
        //   (`para_left + indent`, equivalently hanging subsequent lines at `para_left`).
        let first_line_rel = (para_left + para_indent).clamp(0, content_width_hu);
        let hanging_rel = para_left.clamp(0, content_width_hu);
        let right_rel = (content_width_hu - para_right).clamp(0, content_width_hu);

        let first_line_handle_hu = margin_left + first_line_rel;
        let hanging_handle_hu = margin_left + hanging_rel;
        let right_indent_handle_hu = margin_left + right_rel;

        let tab_stops = stops
            .iter()
            .enumerate()
            .map(|(index, ts)| {
                let (is_dragging, marked_for_removal) = match dragged_tab_idx {
                    Some((di, rm)) if di == index => (true, rm),
                    _ => (false, false),
                };
                let page_x_hu = margin_left + ts.position.raw();
                RulerTabStopHandle {
                    index,
                    position_hu: ts.position.raw(),
                    x_px: hu_to_zoomed_px(page_x_hu, zoom),
                    align: ts.align,
                    leader: ts.leader,
                    is_dragging,
                    marked_for_removal,
                }
            })
            .collect();

        let ticks = build_ruler_ticks(page_width_hu, margin_left, self.unit, zoom);

        HorizontalRulerGeometry {
            section_idx,
            unit: self.unit,
            zoom_scale: zoom,
            page_width_hu,
            page_width_px: hu_to_zoomed_px(page_width_hu, zoom),
            page_margin_left_hu: margin_left,
            page_margin_right_hu: margin_right,
            content_left_px: hu_to_zoomed_px(margin_left, zoom),
            content_right_px: hu_to_zoomed_px(content_right_hu, zoom),
            content_width_hu,
            para_left_margin_hu: para_left,
            para_right_margin_hu: para_right,
            para_indent_hu: para_indent,
            first_line_handle_hu,
            first_line_handle_px: hu_to_zoomed_px(first_line_handle_hu, zoom),
            hanging_handle_hu,
            hanging_handle_px: hu_to_zoomed_px(hanging_handle_hu, zoom),
            right_indent_handle_hu,
            right_indent_handle_px: hu_to_zoomed_px(right_indent_handle_hu, zoom),
            tab_stops,
            ticks,
        }
    }

    /// Compute vertical ruler geometry for `section_idx` at `zoom_scale`.
    pub fn vertical_geometry(
        &self,
        doc: &Document,
        section_idx: usize,
        zoom_scale: f64,
    ) -> VerticalRulerGeometry {
        let zoom = zoom_scale.max(0.05);
        let idx = section_idx.min(doc.sections.len().saturating_sub(1));
        let page_def = doc
            .sections
            .get(idx)
            .map(|s| s.page_def)
            .unwrap_or_default();

        let page_height_hu = page_def.effective_height().raw().max(MIN_CONTENT_HEIGHT_HU);
        let mut margin_top = page_def.margins.top.raw();
        let mut margin_bottom = page_def.margins.bottom.raw();
        let mut header_margin = page_def.header_margin.raw();
        let mut footer_margin = page_def.footer_margin.raw();

        if let Some(drag) = &self.active_drag {
            match drag.handle {
                RulerHandleKind::PageMarginTop => margin_top = drag.current_value_hu,
                RulerHandleKind::PageMarginBottom => margin_bottom = drag.current_value_hu,
                RulerHandleKind::HeaderMargin => header_margin = drag.current_value_hu,
                RulerHandleKind::FooterMargin => footer_margin = drag.current_value_hu,
                _ => {}
            }
        }

        let content_top_hu = margin_top + header_margin;
        let content_bottom_hu = (page_height_hu - margin_bottom - footer_margin)
            .max(content_top_hu + MIN_CONTENT_HEIGHT_HU);
        let ticks = build_ruler_ticks(page_height_hu, content_top_hu, self.unit, zoom);

        VerticalRulerGeometry {
            section_idx: idx,
            unit: self.unit,
            zoom_scale: zoom,
            page_height_hu,
            page_height_px: hu_to_zoomed_px(page_height_hu, zoom),
            page_margin_top_hu: margin_top,
            page_margin_bottom_hu: margin_bottom,
            header_margin_hu: header_margin,
            footer_margin_hu: footer_margin,
            content_top_px: hu_to_zoomed_px(content_top_hu, zoom),
            content_bottom_px: hu_to_zoomed_px(content_bottom_hu, zoom),
            ticks,
        }
    }

    /// Start dragging a horizontal or vertical ruler handle.
    pub fn begin_drag(
        &mut self,
        doc: &Document,
        target_path: NodePath,
        handle: RulerHandleKind,
        pointer_primary_px: f64,
        pointer_cross_px: f64,
        zoom_scale: f64,
    ) -> Result<()> {
        let section_idx = target_path
            .section_index()
            .min(doc.sections.len().saturating_sub(1));
        let page_def = doc
            .sections
            .get(section_idx)
            .map(|s| s.page_def)
            .ok_or_else(|| Hwp2xError::InvalidIndex("Ruler target section missing".to_string()))?;

        let para = resolve_paragraph(doc, &target_path);
        let ps = para.map_or_else(ParaShape::default, |p| {
            doc.doc_info.para_shape(p.para_shape_id)
        });
        let tab_stops = doc
            .doc_info
            .tab_defs
            .iter()
            .find(|td| td.id == ps.tab_def_id)
            .or_else(|| doc.doc_info.tab_defs.first())
            .map_or_else(Vec::new, |td| td.stops.clone());

        if let RulerHandleKind::TabStop { index } = handle
            && index >= tab_stops.len()
        {
            return Err(Hwp2xError::InvalidIndex(format!(
                "Tab stop index {index} out of bounds"
            )));
        }

        let (init_val, init_second) = match handle {
            RulerHandleKind::PageMarginLeft => (page_def.margins.left.raw(), 0),
            RulerHandleKind::PageMarginRight => (page_def.margins.right.raw(), 0),
            RulerHandleKind::PageMarginTop => (page_def.margins.top.raw(), 0),
            RulerHandleKind::PageMarginBottom => (page_def.margins.bottom.raw(), 0),
            RulerHandleKind::HeaderMargin => (page_def.header_margin.raw(), 0),
            RulerHandleKind::FooterMargin => (page_def.footer_margin.raw(), 0),
            RulerHandleKind::FirstLineIndent => (ps.indent.raw(), 0),
            RulerHandleKind::HangingIndent => (ps.margin_left.raw(), ps.indent.raw()),
            RulerHandleKind::LeftIndentBoth => (ps.margin_left.raw(), 0),
            RulerHandleKind::RightIndent => (ps.margin_right.raw(), 0),
            RulerHandleKind::TabStop { index } => (tab_stops[index].position.raw(), 0),
        };

        self.active_drag = Some(ActiveRulerDrag {
            handle,
            section_idx,
            target_path,
            zoom_scale: zoom_scale.max(0.05),
            start_pointer_primary_px: pointer_primary_px,
            start_pointer_cross_px: pointer_cross_px,
            page_width_hu: page_def.effective_width().raw(),
            page_height_hu: page_def.effective_height().raw(),
            page_margin_left_hu: page_def.margins.left.raw(),
            page_margin_right_hu: page_def.margins.right.raw(),
            page_margin_top_hu: page_def.margins.top.raw(),
            page_margin_bottom_hu: page_def.margins.bottom.raw(),
            header_margin_hu: page_def.header_margin.raw(),
            footer_margin_hu: page_def.footer_margin.raw(),
            initial_para_left_hu: ps.margin_left.raw(),
            initial_para_right_hu: ps.margin_right.raw(),
            initial_para_indent_hu: ps.indent.raw(),
            initial_tab_stops: tab_stops,
            current_value_hu: init_val,
            current_second_value_hu: init_second,
            marked_for_removal: false,
        });
        Ok(())
    }

    /// Update an in-progress ruler drag with new pointer coordinates (returns live guide-line preview).
    pub fn update_drag(
        &mut self,
        pointer_primary_px: f64,
        pointer_cross_px: f64,
        bypass_snap: bool,
    ) -> Option<RulerDragPreview> {
        let drag = self.active_drag.as_mut()?;
        let delta_px = pointer_primary_px - drag.start_pointer_primary_px;
        let delta_hu = zoomed_px_to_hu(delta_px, drag.zoom_scale);
        let content_w = (drag.page_width_hu - drag.page_margin_left_hu - drag.page_margin_right_hu)
            .max(MIN_CONTENT_WIDTH_HU);

        let mut anchors = Vec::new();
        if self.snap.snap_to_margins {
            anchors.push(0);
            anchors.push(content_w);
        }
        if self.snap.snap_to_tab_stops {
            for ts in &drag.initial_tab_stops {
                anchors.push(ts.position.raw());
            }
        }

        drag.marked_for_removal = false;

        let (guide_page_hu, snapped_val, tooltip) = match drag.handle {
            RulerHandleKind::PageMarginLeft => {
                let max_l =
                    (drag.page_width_hu - drag.page_margin_right_hu - MIN_CONTENT_WIDTH_HU).max(0);
                let raw = (drag.page_margin_left_hu + delta_hu).clamp(0, max_l);
                let snapped = snap_hwp_unit(raw, &self.snap, &[0], bypass_snap).clamp(0, max_l);
                drag.current_value_hu = snapped;
                (
                    snapped,
                    snapped,
                    format!("왼쪽 여백: {:.1} mm", HwpUnit::new(snapped).to_mm()),
                )
            }
            RulerHandleKind::PageMarginRight => {
                let max_r =
                    (drag.page_width_hu - drag.page_margin_left_hu - MIN_CONTENT_WIDTH_HU).max(0);
                // Moving pointer leftward increases right margin inset.
                let raw = (drag.page_margin_right_hu - delta_hu).clamp(0, max_r);
                let snapped = snap_hwp_unit(raw, &self.snap, &[0], bypass_snap).clamp(0, max_r);
                drag.current_value_hu = snapped;
                (
                    drag.page_width_hu - snapped,
                    snapped,
                    format!("오른쪽 여백: {:.1} mm", HwpUnit::new(snapped).to_mm()),
                )
            }
            RulerHandleKind::PageMarginTop => {
                let max_t = (drag.page_height_hu
                    - drag.page_margin_bottom_hu
                    - drag.header_margin_hu
                    - drag.footer_margin_hu
                    - MIN_CONTENT_HEIGHT_HU)
                    .max(0);
                let raw = (drag.page_margin_top_hu + delta_hu).clamp(0, max_t);
                let snapped = snap_hwp_unit(raw, &self.snap, &[0], bypass_snap).clamp(0, max_t);
                drag.current_value_hu = snapped;
                (
                    snapped,
                    snapped,
                    format!("위쪽 여백: {:.1} mm", HwpUnit::new(snapped).to_mm()),
                )
            }
            RulerHandleKind::PageMarginBottom => {
                let max_b = (drag.page_height_hu
                    - drag.page_margin_top_hu
                    - drag.header_margin_hu
                    - drag.footer_margin_hu
                    - MIN_CONTENT_HEIGHT_HU)
                    .max(0);
                let raw = (drag.page_margin_bottom_hu - delta_hu).clamp(0, max_b);
                let snapped = snap_hwp_unit(raw, &self.snap, &[0], bypass_snap).clamp(0, max_b);
                drag.current_value_hu = snapped;
                (
                    drag.page_height_hu - snapped,
                    snapped,
                    format!("아래쪽 여백: {:.1} mm", HwpUnit::new(snapped).to_mm()),
                )
            }
            RulerHandleKind::HeaderMargin => {
                let max_h = (drag.page_height_hu
                    - drag.page_margin_top_hu
                    - drag.page_margin_bottom_hu
                    - drag.footer_margin_hu
                    - MIN_CONTENT_HEIGHT_HU)
                    .max(0);
                let raw = (drag.header_margin_hu + delta_hu).clamp(0, max_h);
                let snapped = snap_hwp_unit(raw, &self.snap, &[0], bypass_snap).clamp(0, max_h);
                drag.current_value_hu = snapped;
                (
                    drag.page_margin_top_hu + snapped,
                    snapped,
                    format!("머리말 여백: {:.1} mm", HwpUnit::new(snapped).to_mm()),
                )
            }
            RulerHandleKind::FooterMargin => {
                let max_f = (drag.page_height_hu
                    - drag.page_margin_top_hu
                    - drag.page_margin_bottom_hu
                    - drag.header_margin_hu
                    - MIN_CONTENT_HEIGHT_HU)
                    .max(0);
                let raw = (drag.footer_margin_hu - delta_hu).clamp(0, max_f);
                let snapped = snap_hwp_unit(raw, &self.snap, &[0], bypass_snap).clamp(0, max_f);
                drag.current_value_hu = snapped;
                (
                    drag.page_height_hu - drag.page_margin_bottom_hu - snapped,
                    snapped,
                    format!("꼬리말 여백: {:.1} mm", HwpUnit::new(snapped).to_mm()),
                )
            }
            RulerHandleKind::FirstLineIndent => {
                // First-line position relative to content left = `margin_left + indent`.
                let max_x = (content_w - drag.initial_para_right_hu - MIN_CELL_WIDTH_HU).max(0);
                let initial_first_x = drag.initial_para_left_hu + drag.initial_para_indent_hu;
                let raw_first_x = (initial_first_x + delta_hu).clamp(0, max_x);
                let snapped_first_x =
                    snap_hwp_unit(raw_first_x, &self.snap, &anchors, bypass_snap).clamp(0, max_x);
                let new_indent = snapped_first_x - drag.initial_para_left_hu;
                drag.current_value_hu = new_indent;
                let kind_label = if new_indent >= 0 {
                    "첫 줄 들여쓰기"
                } else {
                    "첫 줄 내어쓰기"
                };
                (
                    drag.page_margin_left_hu + snapped_first_x,
                    new_indent,
                    format!(
                        "{kind_label}: {:.1} pt",
                        HwpUnit::new(new_indent.abs()).to_pt()
                    ),
                )
            }
            RulerHandleKind::HangingIndent => {
                // Keep first-line absolute X fixed while moving wrapped-line `margin_left`.
                let max_x = (content_w - drag.initial_para_right_hu - MIN_CELL_WIDTH_HU).max(0);
                let fixed_first_x = drag.initial_para_left_hu + drag.initial_para_indent_hu;
                let raw_left = (drag.initial_para_left_hu + delta_hu).clamp(0, max_x);
                let snapped_left =
                    snap_hwp_unit(raw_left, &self.snap, &anchors, bypass_snap).clamp(0, max_x);
                let new_indent = fixed_first_x - snapped_left;
                drag.current_value_hu = snapped_left;
                drag.current_second_value_hu = new_indent;
                (
                    drag.page_margin_left_hu + snapped_left,
                    snapped_left,
                    format!(
                        "내어쓰기 기준: {:.1} pt",
                        HwpUnit::new(snapped_left).to_pt()
                    ),
                )
            }
            RulerHandleKind::LeftIndentBoth => {
                // Shift `margin_left` while keeping `indent` delta unchanged.
                let max_left = (content_w - drag.initial_para_right_hu - MIN_CELL_WIDTH_HU).max(0);
                let min_left = (-drag.initial_para_indent_hu).max(0);
                let raw_left = (drag.initial_para_left_hu + delta_hu).clamp(min_left, max_left);
                let snapped_left = snap_hwp_unit(raw_left, &self.snap, &anchors, bypass_snap)
                    .clamp(min_left, max_left);
                drag.current_value_hu = snapped_left;
                (
                    drag.page_margin_left_hu + snapped_left,
                    snapped_left,
                    format!(
                        "왼쪽 여백(문단): {:.1} pt",
                        HwpUnit::new(snapped_left).to_pt()
                    ),
                )
            }
            RulerHandleKind::RightIndent => {
                let max_right = (content_w - drag.initial_para_left_hu - MIN_CELL_WIDTH_HU).max(0);
                // Moving pointer leftward increases right indent inset.
                let raw_right = (drag.initial_para_right_hu - delta_hu).clamp(0, max_right);
                let snapped_right =
                    snap_hwp_unit(raw_right, &self.snap, &anchors, bypass_snap).clamp(0, max_right);
                drag.current_value_hu = snapped_right;
                (
                    drag.page_margin_left_hu + content_w - snapped_right,
                    snapped_right,
                    format!(
                        "오른쪽 여백(문단): {:.1} pt",
                        HwpUnit::new(snapped_right).to_pt()
                    ),
                )
            }
            RulerHandleKind::TabStop { index } => {
                let cross_dist = (pointer_cross_px - drag.start_pointer_cross_px).abs();
                let tear_off = cross_dist > self.snap.tear_off_threshold_px;
                drag.marked_for_removal = tear_off;
                let init_pos = drag
                    .initial_tab_stops
                    .get(index)
                    .map_or(0, |s| s.position.raw());
                let raw_pos = (init_pos + delta_hu).clamp(0, content_w);
                let snapped_pos = snap_hwp_unit(raw_pos, &self.snap, &[0, content_w], bypass_snap)
                    .clamp(0, content_w);
                drag.current_value_hu = snapped_pos;
                let tip = if tear_off {
                    "탭 정지 삭제 (놓으면 제거)".to_string()
                } else {
                    format!("탭 위치: {:.1} pt", HwpUnit::new(snapped_pos).to_pt())
                };
                (drag.page_margin_left_hu + snapped_pos, snapped_pos, tip)
            }
        };

        Some(RulerDragPreview {
            handle: drag.handle,
            guide_line_px: hu_to_zoomed_px(guide_page_hu, drag.zoom_scale),
            snapped_value_hu: snapped_val,
            delta_hu,
            marked_for_removal: drag.marked_for_removal,
            tooltip,
        })
    }

    /// Commit the active ruler drag atomically into [`DocumentCore`] (single Undo entry).
    pub fn commit_drag(&mut self, core: &mut DocumentCore) -> Result<bool> {
        let Some(drag) = self.active_drag.take() else {
            return Ok(false);
        };
        let dirty = match drag.handle {
            RulerHandleKind::PageMarginLeft
            | RulerHandleKind::PageMarginRight
            | RulerHandleKind::PageMarginTop
            | RulerHandleKind::PageMarginBottom
            | RulerHandleKind::HeaderMargin
            | RulerHandleKind::FooterMargin => DirtyRegion::Section {
                section: drag.section_idx,
            },
            _ => dirty_region_for_path(&drag.target_path),
        };

        commit_editor_mutation(core, "RulerDragCommit", dirty, |doc| {
            match drag.handle {
                RulerHandleKind::PageMarginLeft => {
                    if let Some(sec) = doc.sections.get_mut(drag.section_idx) {
                        sec.page_def.margins.left = HwpUnit::new(drag.current_value_hu);
                    }
                }
                RulerHandleKind::PageMarginRight => {
                    if let Some(sec) = doc.sections.get_mut(drag.section_idx) {
                        sec.page_def.margins.right = HwpUnit::new(drag.current_value_hu);
                    }
                }
                RulerHandleKind::PageMarginTop => {
                    if let Some(sec) = doc.sections.get_mut(drag.section_idx) {
                        sec.page_def.margins.top = HwpUnit::new(drag.current_value_hu);
                    }
                }
                RulerHandleKind::PageMarginBottom => {
                    if let Some(sec) = doc.sections.get_mut(drag.section_idx) {
                        sec.page_def.margins.bottom = HwpUnit::new(drag.current_value_hu);
                    }
                }
                RulerHandleKind::HeaderMargin => {
                    if let Some(sec) = doc.sections.get_mut(drag.section_idx) {
                        sec.page_def.header_margin = HwpUnit::new(drag.current_value_hu);
                    }
                }
                RulerHandleKind::FooterMargin => {
                    if let Some(sec) = doc.sections.get_mut(drag.section_idx) {
                        sec.page_def.footer_margin = HwpUnit::new(drag.current_value_hu);
                    }
                }
                RulerHandleKind::FirstLineIndent => {
                    update_para_shape_in_doc(doc, &drag.target_path, |ps| {
                        ps.indent = HwpUnit::new(drag.current_value_hu);
                    })?;
                }
                RulerHandleKind::HangingIndent => {
                    update_para_shape_in_doc(doc, &drag.target_path, |ps| {
                        ps.margin_left = HwpUnit::new(drag.current_value_hu);
                        ps.indent = HwpUnit::new(drag.current_second_value_hu);
                    })?;
                }
                RulerHandleKind::LeftIndentBoth => {
                    update_para_shape_in_doc(doc, &drag.target_path, |ps| {
                        ps.margin_left = HwpUnit::new(drag.current_value_hu);
                    })?;
                }
                RulerHandleKind::RightIndent => {
                    update_para_shape_in_doc(doc, &drag.target_path, |ps| {
                        ps.margin_right = HwpUnit::new(drag.current_value_hu);
                    })?;
                }
                RulerHandleKind::TabStop { index } => {
                    let mut stops = drag.initial_tab_stops.clone();
                    if drag.marked_for_removal {
                        if index < stops.len() {
                            stops.remove(index);
                        }
                    } else if let Some(s) = stops.get_mut(index) {
                        s.position = HwpUnit::new(drag.current_value_hu);
                    }
                    stops.sort_by_key(|s| s.position);
                    apply_tab_stops_to_paragraph(doc, &drag.target_path, stops)?;
                }
            }
            Ok(true)
        })
    }

    /// Click an empty horizontal ruler track coordinate (page-space CSS px) to insert a snapped [`TabStop`].
    #[allow(clippy::too_many_arguments)]
    pub fn add_tab_stop_at_px(
        &self,
        core: &mut DocumentCore,
        target_path: &NodePath,
        page_x_px: f64,
        zoom_scale: f64,
        align: Option<TabAlign>,
        leader: Option<BorderLineKind>,
        bypass_snap: bool,
    ) -> Result<TabStop> {
        let geom = self.horizontal_geometry(core.document(), target_path, zoom_scale);
        let raw_page_hu = zoomed_px_to_hu(page_x_px, zoom_scale);
        let raw_rel_hu = (raw_page_hu - geom.page_margin_left_hu).clamp(0, geom.content_width_hu);
        let snapped_hu = snap_hwp_unit(
            raw_rel_hu,
            &self.snap,
            &[0, geom.content_width_hu],
            bypass_snap,
        )
        .clamp(0, geom.content_width_hu);

        let new_stop = TabStop {
            position: HwpUnit::new(snapped_hu),
            align: align.unwrap_or(self.default_new_tab_align),
            leader: leader.unwrap_or(self.default_new_tab_leader),
        };
        let path_clone = target_path.clone();
        let dirty = dirty_region_for_path(target_path);

        commit_editor_mutation(core, "RulerAddTabStop", dirty, |doc| {
            let ps_id = resolve_paragraph(doc, &path_clone)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex("Tab stop target paragraph missing".to_string())
                })?
                .para_shape_id;
            let ps = doc.doc_info.para_shape(ps_id);
            let mut stops = doc
                .doc_info
                .tab_defs
                .iter()
                .find(|td| td.id == ps.tab_def_id)
                .or_else(|| doc.doc_info.tab_defs.first())
                .map_or_else(Vec::new, |td| td.stops.clone());
            // Deduplicate if clicking right on an existing stop within 150 HWPUNIT.
            stops.retain(|s| (s.position.raw() - new_stop.position.raw()).abs() > 150);
            stops.push(new_stop);
            stops.sort_by_key(|s| s.position);
            apply_tab_stops_to_paragraph(doc, &path_clone, stops)?;
            Ok(new_stop)
        })
    }

    /// Remove a tab stop by index from `target_path`'s paragraph `TabDef` atomically.
    pub fn remove_tab_stop(
        &self,
        core: &mut DocumentCore,
        target_path: &NodePath,
        index: usize,
    ) -> Result<bool> {
        let path_clone = target_path.clone();
        let dirty = dirty_region_for_path(target_path);
        commit_editor_mutation(core, "RulerRemoveTabStop", dirty, |doc| {
            let ps_id = resolve_paragraph(doc, &path_clone)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex("Tab stop target paragraph missing".to_string())
                })?
                .para_shape_id;
            let ps = doc.doc_info.para_shape(ps_id);
            let mut stops = doc
                .doc_info
                .tab_defs
                .iter()
                .find(|td| td.id == ps.tab_def_id)
                .or_else(|| doc.doc_info.tab_defs.first())
                .map_or_else(Vec::new, |td| td.stops.clone());
            if index >= stops.len() {
                return Ok(false);
            }
            stops.remove(index);
            apply_tab_stops_to_paragraph(doc, &path_clone, stops)?;
            Ok(true)
        })
    }
}

fn build_ruler_ticks(
    total_hu: i32,
    content_origin_hu: i32,
    unit: RulerUnit,
    zoom: f64,
) -> Vec<RulerTick> {
    let major = unit.major_step_hu().max(100);
    let subs = unit.subdivisions().max(1) as i32;
    let minor = (major / subs).max(50);

    let first_k = -(content_origin_hu / minor) - 1;
    let last_k = ((total_hu - content_origin_hu) / minor) + 1;
    let mut ticks = Vec::new();

    for k in first_k..=last_k {
        let rel_hu = k * minor;
        let page_hu = content_origin_hu + rel_hu;
        if page_hu < 0 || page_hu > total_hu {
            continue;
        }
        let is_major = k % subs == 0;
        let label = if is_major {
            Some(unit.format_major_label(rel_hu))
        } else {
            None
        };
        ticks.push(RulerTick {
            page_pos_hu: page_hu,
            content_pos_hu: rel_hu,
            pos_px: hu_to_zoomed_px(page_hu, zoom),
            is_major,
            label,
        });
    }
    ticks
}

fn intern_para_shape(info: &mut DocInfo, ps: ParaShape) -> u16 {
    if let Some(existing) = info.para_shapes.iter().find(|e| {
        e.alignment == ps.alignment
            && e.margin_left == ps.margin_left
            && e.margin_right == ps.margin_right
            && e.indent == ps.indent
            && e.space_before == ps.space_before
            && e.space_after == ps.space_after
            && e.line_spacing_kind == ps.line_spacing_kind
            && e.line_spacing_value == ps.line_spacing_value
            && e.tab_def_id == ps.tab_def_id
            && e.heading_kind == ps.heading_kind
            && e.heading_id == ps.heading_id
            && e.heading_level == ps.heading_level
            && e.page_break_before == ps.page_break_before
    }) {
        return existing.id;
    }
    info.push_para_shape(ps)
}

fn intern_tab_def(info: &mut DocInfo, stops: Vec<TabStop>) -> u16 {
    if let Some(existing) = info.tab_defs.iter().find(|td| td.stops == stops) {
        return existing.id;
    }
    let next_id = info
        .tab_defs
        .iter()
        .map(|td| td.id)
        .max()
        .map_or(0, |m| m.saturating_add(1));
    info.tab_defs.push(TabDef {
        id: next_id,
        auto_tab_left: false,
        auto_tab_right: false,
        stops,
    });
    next_id
}

fn update_para_shape_in_doc(
    doc: &mut Document,
    path: &NodePath,
    f: impl FnOnce(&mut ParaShape),
) -> Result<()> {
    let cur_ps_id = resolve_paragraph(doc, path)
        .ok_or_else(|| Hwp2xError::InvalidIndex("Target paragraph missing".to_string()))?
        .para_shape_id;
    let mut next_ps = doc.doc_info.para_shape(cur_ps_id);
    f(&mut next_ps);
    let new_id = intern_para_shape(&mut doc.doc_info, next_ps);
    if let Some(p) = resolve_paragraph_mut(doc, path) {
        p.para_shape_id = new_id;
    }
    Ok(())
}

fn apply_tab_stops_to_paragraph(
    doc: &mut Document,
    path: &NodePath,
    stops: Vec<TabStop>,
) -> Result<()> {
    let tab_def_id = intern_tab_def(&mut doc.doc_info, stops);
    update_para_shape_in_doc(doc, path, |ps| {
        ps.tab_def_id = tab_def_id;
    })
}

// ---------------------------------------------------------------------------
// Interactive Table Column & Row Border Resizing Controller
// ---------------------------------------------------------------------------

/// Redistribution policy when dragging a vertical table column border.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TableResizeMode {
    /// Adjusts `col[i]` and `col[i+1]` inversely, keeping total table width constant (default).
    #[default]
    ProportionalSplit,
    /// Resizes `col[i]` and shifts all columns to its right (grows/shrinks total table width).
    RippleRight,
    /// Resizes `col[i]` and distributes `-delta` evenly across all columns `i+1..n`.
    UniformRight,
}

/// Interactive hit-testable border handle on a table grid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableBorderHandle {
    pub axis: TableBorderAxis,
    /// Boundary coordinate in HWPUNIT relative to table top-left origin.
    pub coord_hu: i32,
    /// Zoomed page-space coordinate in CSS pixels.
    pub coord_px: f64,
    pub span_start_px: f64,
    pub span_end_px: f64,
}

/// Complete live table grid geometry overlay (column x-lines, row y-lines, and drag handles).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableGeometryOverlay {
    pub table_path: TableAddress,
    pub page_idx: usize,
    pub origin_x_px: f64,
    pub origin_y_px: f64,
    pub zoom_scale: f64,
    pub total_width_hu: i32,
    pub total_height_hu: i32,
    pub col_widths_hu: Vec<i32>,
    pub row_heights_hu: Vec<i32>,
    pub col_handles: Vec<TableBorderHandle>,
    pub row_handles: Vec<TableBorderHandle>,
}

/// Live preview returned while dragging a table column or row border.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableResizePreview {
    pub axis: TableBorderAxis,
    pub clamped: bool,
    pub guide_coord_px: f64,
    pub col_widths_hu: Vec<i32>,
    pub row_heights_hu: Vec<i32>,
    pub total_width_hu: i32,
    pub total_height_hu: i32,
}

#[derive(Debug, Clone)]
struct ActiveTableResize {
    table_path: TableAddress,
    axis: TableBorderAxis,
    mode: TableResizeMode,
    origin_x_px: f64,
    origin_y_px: f64,
    zoom_scale: f64,
    max_table_width_hu: i32,
    initial_col_widths_hu: Vec<i32>,
    initial_row_heights_hu: Vec<i32>,
    current_col_widths_hu: Vec<i32>,
    current_row_heights_hu: Vec<i32>,
}

/// Controller for interactive table column-border and row-border resizing with minimum clamping.
#[derive(Debug, Clone)]
pub struct TableResizeController {
    pub min_cell_width_hu: i32,
    pub min_cell_height_hu: i32,
    pub snap: SnapConfig,
    active_resize: Option<ActiveTableResize>,
}

impl Default for TableResizeController {
    fn default() -> Self {
        Self::new()
    }
}

impl TableResizeController {
    pub fn new() -> Self {
        Self {
            min_cell_width_hu: MIN_CELL_WIDTH_HU,
            min_cell_height_hu: MIN_CELL_HEIGHT_HU,
            snap: SnapConfig::default(),
            active_resize: None,
        }
    }

    pub fn is_resizing(&self) -> bool {
        self.active_resize.is_some()
    }

    pub fn cancel_resize(&mut self) {
        self.active_resize = None;
    }

    /// Derive canonical per-column widths and per-row heights from any [`Table`] (including merged cells).
    pub fn extract_grid_metrics(table: &Table) -> (Vec<i32>, Vec<i32>) {
        let cols = usize::from(table.col_count.max(1));
        let rows = table.rows.len().max(usize::from(table.row_count)).max(1);
        let fallback_col_w = (table.width.raw() / cols as i32).max(MIN_CELL_WIDTH_HU);

        let mut col_widths = vec![0i32; cols];
        // First pass: prefer unmerged 1-col cells as ground truth.
        for row in &table.rows {
            for cell in &row.cells {
                let c = usize::from(cell.col);
                if cell.col_span <= 1 && c < cols && cell.width.raw() > 0 && col_widths[c] == 0 {
                    col_widths[c] = cell.width.raw();
                }
            }
        }
        // Second pass: fill any remaining columns from spanned cells or fallback.
        for row in &table.rows {
            for cell in &row.cells {
                let c = usize::from(cell.col);
                let span = usize::from(cell.col_span.max(1));
                if span > 1 && cell.width.raw() > 0 {
                    let per = (cell.width.raw() / span as i32).max(MIN_CELL_WIDTH_HU);
                    for slot in col_widths.iter_mut().skip(c).take(span) {
                        if *slot == 0 {
                            *slot = per;
                        }
                    }
                }
            }
        }
        for w in &mut col_widths {
            if *w <= 0 {
                *w = fallback_col_w;
            }
        }

        let mut row_heights = vec![0i32; rows];
        for (r_idx, row) in table.rows.iter().enumerate() {
            let mut best_h = 0i32;
            for cell in &row.cells {
                if cell.row_span <= 1 {
                    best_h = best_h.max(cell.height.raw());
                } else {
                    let per = cell.height.raw() / i32::from(cell.row_span.max(1));
                    best_h = best_h.max(per);
                }
            }
            if r_idx < rows {
                row_heights[r_idx] = if best_h > 0 {
                    best_h
                } else {
                    HwpUnit::from_mm(8.0).raw()
                };
            }
        }
        for h in &mut row_heights {
            if *h <= 0 {
                *h = HwpUnit::from_mm(8.0).raw();
            }
        }

        (col_widths, row_heights)
    }

    /// Build a [`TableGeometryOverlay`] for rendering border handles and hit-testing.
    pub fn build_overlay(
        &self,
        doc: &Document,
        table_path: &TableAddress,
        page_idx: usize,
        origin_x_px: f64,
        origin_y_px: f64,
        zoom_scale: f64,
    ) -> Option<TableGeometryOverlay> {
        let zoom = zoom_scale.max(0.05);
        let table = table_path.resolve(doc)?;
        let (mut col_widths, mut row_heights) = Self::extract_grid_metrics(table);

        if let Some(active) = &self.active_resize
            && &active.table_path == table_path
        {
            col_widths = active.current_col_widths_hu.clone();
            row_heights = active.current_row_heights_hu.clone();
        }

        let total_width_hu: i32 = col_widths.iter().sum();
        let total_height_hu: i32 = row_heights.iter().sum();
        let total_w_px = hu_to_zoomed_px(total_width_hu, zoom);
        let total_h_px = hu_to_zoomed_px(total_height_hu, zoom);

        let mut col_handles = Vec::with_capacity(col_widths.len());
        let mut x_acc = 0i32;
        for (col_idx, &w) in col_widths.iter().enumerate() {
            x_acc += w;
            col_handles.push(TableBorderHandle {
                axis: TableBorderAxis::ColEdge { col: col_idx },
                coord_hu: x_acc,
                coord_px: origin_x_px + hu_to_zoomed_px(x_acc, zoom),
                span_start_px: origin_y_px,
                span_end_px: origin_y_px + total_h_px,
            });
        }

        let mut row_handles = Vec::with_capacity(row_heights.len());
        let mut y_acc = 0i32;
        for (row_idx, &h) in row_heights.iter().enumerate() {
            y_acc += h;
            row_handles.push(TableBorderHandle {
                axis: TableBorderAxis::RowEdge { row: row_idx },
                coord_hu: y_acc,
                coord_px: origin_y_px + hu_to_zoomed_px(y_acc, zoom),
                span_start_px: origin_x_px,
                span_end_px: origin_x_px + total_w_px,
            });
        }

        Some(TableGeometryOverlay {
            table_path: table_path.clone(),
            page_idx,
            origin_x_px,
            origin_y_px,
            zoom_scale: zoom,
            total_width_hu,
            total_height_hu,
            col_widths_hu: col_widths,
            row_heights_hu: row_heights,
            col_handles,
            row_handles,
        })
    }

    /// Begin dragging a table column or row border.
    #[allow(clippy::too_many_arguments)]
    pub fn begin_resize(
        &mut self,
        doc: &Document,
        table_path: TableAddress,
        axis: TableBorderAxis,
        mode: TableResizeMode,
        origin_x_px: f64,
        origin_y_px: f64,
        zoom_scale: f64,
    ) -> Result<()> {
        let table = table_path
            .resolve(doc)
            .ok_or_else(|| Hwp2xError::InvalidIndex("Resize target table missing".to_string()))?;
        let (col_widths, row_heights) = Self::extract_grid_metrics(table);

        match axis {
            TableBorderAxis::ColEdge { col } if col >= col_widths.len() => {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Column border index {col} out of bounds"
                )));
            }
            TableBorderAxis::RowEdge { row } if row >= row_heights.len() => {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Row border index {row} out of bounds"
                )));
            }
            _ => {}
        }

        let max_table_width_hu = doc
            .sections
            .get(table_path.section)
            .map_or(HwpUnit::A4_WIDTH.raw(), |s| {
                s.page_def.content_width().raw()
            });

        self.active_resize = Some(ActiveTableResize {
            table_path,
            axis,
            mode,
            origin_x_px,
            origin_y_px,
            zoom_scale: zoom_scale.max(0.05),
            max_table_width_hu,
            current_col_widths_hu: col_widths.clone(),
            current_row_heights_hu: row_heights.clone(),
            initial_col_widths_hu: col_widths,
            initial_row_heights_hu: row_heights,
        });
        Ok(())
    }

    /// Update an in-progress border drag by `delta_px`, clamping strictly to minimum cell bounds.
    pub fn update_resize(
        &mut self,
        delta_px: f64,
        bypass_snap: bool,
    ) -> Option<TableResizePreview> {
        let active = self.active_resize.as_mut()?;
        let raw_delta_hu = zoomed_px_to_hu(delta_px, active.zoom_scale);
        let snapped_delta_hu = if bypass_snap || !self.snap.enabled {
            raw_delta_hu
        } else {
            snap_hwp_unit(raw_delta_hu, &self.snap, &[0], false)
        };

        let min_w = self.min_cell_width_hu.max(200);
        let min_h = self.min_cell_height_hu.max(200);
        let clamped;

        match active.axis {
            TableBorderAxis::ColEdge { col } => {
                let mut widths = active.initial_col_widths_hu.clone();
                let n = widths.len();
                let is_last_col = col + 1 >= n;
                let effective_mode = if is_last_col {
                    TableResizeMode::RippleRight
                } else {
                    active.mode
                };

                match effective_mode {
                    TableResizeMode::ProportionalSplit => {
                        let min_delta = min_w - widths[col];
                        let max_delta = widths[col + 1] - min_w;
                        let applied = snapped_delta_hu.clamp(min_delta, max_delta);
                        clamped = applied != snapped_delta_hu;
                        widths[col] += applied;
                        widths[col + 1] -= applied;
                    }
                    TableResizeMode::RippleRight => {
                        let init_total: i32 = widths.iter().sum();
                        let max_grow = (active.max_table_width_hu - init_total).max(0);
                        let min_delta = min_w - widths[col];
                        let applied = snapped_delta_hu.clamp(min_delta, max_grow);
                        clamped = applied != snapped_delta_hu;
                        widths[col] += applied;
                    }
                    TableResizeMode::UniformRight => {
                        let right_count = (n - 1 - col) as i32;
                        let right_slack: i32 = widths[(col + 1)..]
                            .iter()
                            .map(|&w| (w - min_w).max(0))
                            .sum();
                        let min_delta = min_w - widths[col];
                        let applied = snapped_delta_hu.clamp(min_delta, right_slack);
                        clamped = applied != snapped_delta_hu;
                        widths[col] += applied;
                        let mut remaining = -applied;
                        for w in &mut widths[(col + 1)..] {
                            let share = remaining / right_count.max(1);
                            let proposed = (*w + share).max(min_w);
                            let actual_diff = proposed - *w;
                            *w = proposed;
                            remaining -= actual_diff;
                        }
                        // Put any integer-division rounding remainder onto the last column safely.
                        if remaining != 0
                            && let Some(last) = widths.last_mut()
                        {
                            *last = (*last + remaining).max(min_w);
                        }
                    }
                }

                active.current_col_widths_hu = widths;
                let x_hu: i32 = active.current_col_widths_hu[..=col].iter().sum();
                let guide_coord_px = active.origin_x_px + hu_to_zoomed_px(x_hu, active.zoom_scale);
                let total_w: i32 = active.current_col_widths_hu.iter().sum();
                let total_h: i32 = active.current_row_heights_hu.iter().sum();

                Some(TableResizePreview {
                    axis: active.axis,
                    clamped,
                    guide_coord_px,
                    col_widths_hu: active.current_col_widths_hu.clone(),
                    row_heights_hu: active.current_row_heights_hu.clone(),
                    total_width_hu: total_w,
                    total_height_hu: total_h,
                })
            }
            TableBorderAxis::RowEdge { row } => {
                let mut heights = active.initial_row_heights_hu.clone();
                let min_delta = min_h - heights[row];
                let applied = snapped_delta_hu.max(min_delta);
                clamped = applied != snapped_delta_hu;
                heights[row] += applied;
                active.current_row_heights_hu = heights;

                let y_hu: i32 = active.current_row_heights_hu[..=row].iter().sum();
                let guide_coord_px = active.origin_y_px + hu_to_zoomed_px(y_hu, active.zoom_scale);
                let total_w: i32 = active.current_col_widths_hu.iter().sum();
                let total_h: i32 = active.current_row_heights_hu.iter().sum();

                Some(TableResizePreview {
                    axis: active.axis,
                    clamped,
                    guide_coord_px,
                    col_widths_hu: active.current_col_widths_hu.clone(),
                    row_heights_hu: active.current_row_heights_hu.clone(),
                    total_width_hu: total_w,
                    total_height_hu: total_h,
                })
            }
        }
    }

    /// Commit the resized column widths / row heights into [`DocumentCore`] atomically,
    /// recalculating widths & heights of all merged (`col_span > 1` / `row_span > 1`) cells cleanly.
    pub fn commit_resize(&mut self, core: &mut DocumentCore) -> Result<bool> {
        let Some(active) = self.active_resize.take() else {
            return Ok(false);
        };
        let dirty = DirtyRegion::Paragraph {
            section: active.table_path.section,
            paragraph: active.table_path.paragraph,
        };
        let col_widths = active.current_col_widths_hu;
        let row_heights = active.current_row_heights_hu;
        let table_path = active.table_path;

        commit_editor_mutation(core, "TableBorderResize", dirty, |doc| {
            let table = table_path.resolve_mut(doc).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Table missing on resize commit".to_string())
            })?;
            apply_grid_metrics_to_table(table, &col_widths, &row_heights);
            Ok(true)
        })
    }
}

/// Apply canonical column widths & row heights to every cell in `table`, summing spans cleanly.
pub fn apply_grid_metrics_to_table(table: &mut Table, col_widths: &[i32], row_heights: &[i32]) {
    let total_w: i32 = col_widths.iter().sum();
    let total_h: i32 = row_heights.iter().sum();
    table.width = HwpUnit::new(total_w.max(MIN_CELL_WIDTH_HU));
    table.height = HwpUnit::new(total_h.max(MIN_CELL_HEIGHT_HU));

    for (r_idx, row) in table.rows.iter_mut().enumerate() {
        for cell in &mut row.cells {
            let c_start = usize::from(cell.col);
            let c_span = usize::from(cell.col_span.max(1));
            let c_end = (c_start + c_span).min(col_widths.len());
            if c_start < c_end {
                let w: i32 = col_widths[c_start..c_end].iter().sum();
                cell.width = HwpUnit::new(w.max(MIN_CELL_WIDTH_HU));
            }

            let r_start = usize::from(cell.row).min(r_idx);
            let r_span = usize::from(cell.row_span.max(1));
            let r_end = (r_start + r_span).min(row_heights.len());
            if r_start < r_end {
                let h: i32 = row_heights[r_start..r_end].iter().sum();
                cell.height = HwpUnit::new(h.max(MIN_CELL_HEIGHT_HU));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Drag-and-Drop Paragraph & Table-Row Reordering with Drop Indicator Line
// ---------------------------------------------------------------------------

/// Visual bounding box of a single reorderable paragraph or table row.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReorderBlockBox {
    pub index: usize,
    pub page_idx: usize,
    pub x_start_px: f64,
    pub x_end_px: f64,
    pub top_y_px: f64,
    pub bottom_y_px: f64,
}

/// What kind of structural range is currently being dragged for reordering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ReorderSource {
    Paragraphs {
        section: usize,
        /// Inclusive source paragraph range `start..=end`.
        start_para: usize,
        end_para: usize,
    },
    TableRows {
        table_path: TableAddress,
        /// Inclusive source row range `start..=end`.
        start_row: usize,
        end_row: usize,
    },
}

/// Visual horizontal insertion guide line rendered while dragging a paragraph or table row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropIndicatorLine {
    pub page_idx: usize,
    pub x_start_px: f64,
    pub x_end_px: f64,
    pub y_px: f64,
    /// Target insertion slot (`0..=block_count`, inserting *before* `target_index`).
    pub target_index: usize,
    pub is_valid: bool,
    pub label: String,
}

#[derive(Debug, Clone)]
struct ActiveReorderDrag {
    source: ReorderSource,
    blocks: Vec<ReorderBlockBox>,
    indicator: Option<DropIndicatorLine>,
}

/// Interactive drag-and-drop controller for paragraph and table-row reordering.
#[derive(Debug, Clone, Default)]
pub struct DragReorderController {
    active: Option<ActiveReorderDrag>,
}

impl DragReorderController {
    pub fn new() -> Self {
        Self { active: None }
    }

    pub fn is_dragging(&self) -> bool {
        self.active.is_some()
    }

    pub fn current_indicator(&self) -> Option<&DropIndicatorLine> {
        self.active.as_ref().and_then(|a| a.indicator.as_ref())
    }

    pub fn cancel(&mut self) {
        self.active = None;
    }

    /// Start dragging a paragraph range or table row range over measured `blocks`.
    pub fn begin_reorder(&mut self, source: ReorderSource, blocks: Vec<ReorderBlockBox>) {
        self.active = Some(ActiveReorderDrag {
            source,
            blocks,
            indicator: None,
        });
    }

    /// Update pointer position `(page_idx, y_px)` and compute the live [`DropIndicatorLine`].
    pub fn update_pointer(
        &mut self,
        doc: &Document,
        page_idx: usize,
        pointer_y_px: f64,
    ) -> Option<DropIndicatorLine> {
        let active = self.active.as_mut()?;
        if active.blocks.is_empty() {
            active.indicator = None;
            return None;
        }

        // Find the nearest insertion boundary (before block i, or after the last block).
        let mut best_slot = 0usize;
        let mut best_dist = f64::INFINITY;
        let mut best_line_y = active.blocks[0].top_y_px;
        let mut best_x0 = active.blocks[0].x_start_px;
        let mut best_x1 = active.blocks[0].x_end_px;
        let mut best_page = active.blocks[0].page_idx;

        for (i, blk) in active.blocks.iter().enumerate() {
            let page_penalty = if blk.page_idx == page_idx {
                0.0
            } else {
                50_000.0
            };
            let mid_y = 0.5 * (blk.top_y_px + blk.bottom_y_px);

            let (slot, y_line) = if pointer_y_px <= mid_y {
                (blk.index, blk.top_y_px)
            } else {
                (blk.index + 1, blk.bottom_y_px)
            };
            let dist = (pointer_y_px - y_line).abs() + page_penalty;
            if dist < best_dist || (i == 0 && best_dist.is_infinite()) {
                best_dist = dist;
                best_slot = slot;
                best_line_y = y_line;
                best_x0 = blk.x_start_px;
                best_x1 = blk.x_end_px;
                best_page = blk.page_idx;
            }
        }

        let (is_valid, label) = validate_drop_slot(doc, &active.source, best_slot);
        let line = DropIndicatorLine {
            page_idx: best_page,
            x_start_px: best_x0,
            x_end_px: best_x1,
            y_px: best_line_y,
            target_index: best_slot,
            is_valid,
            label,
        };
        active.indicator = Some(line.clone());
        Some(line)
    }

    /// Commit the drag-and-drop reorder into [`DocumentCore`] in a single Undoable transaction.
    /// Returns `Ok(Some(new_start_index))` if a valid move occurred, or `Ok(None)` if no-op/invalid.
    pub fn commit(&mut self, core: &mut DocumentCore) -> Result<Option<usize>> {
        let Some(active) = self.active.take() else {
            return Ok(None);
        };
        let Some(indicator) = active.indicator else {
            return Ok(None);
        };
        if !indicator.is_valid {
            return Ok(None);
        }

        match active.source {
            ReorderSource::Paragraphs {
                section,
                start_para,
                end_para,
            } => {
                let lo = start_para.min(end_para);
                let hi = start_para.max(end_para);
                let target = indicator.target_index;
                let dirty = DirtyRegion::Section { section };
                commit_editor_mutation(core, "DragReorderParagraphs", dirty, |doc| {
                    let sec = doc.sections.get_mut(section).ok_or_else(|| {
                        Hwp2xError::InvalidIndex(format!("Section {section} out of bounds"))
                    })?;
                    if hi >= sec.paragraphs.len() {
                        return Err(Hwp2xError::InvalidIndex(
                            "Reorder paragraph range out of bounds".to_string(),
                        ));
                    }
                    let count = hi - lo + 1;
                    let moved: Vec<_> = sec.paragraphs.drain(lo..=hi).collect();
                    let insert_at = if target > hi {
                        target.saturating_sub(count)
                    } else {
                        target
                    }
                    .min(sec.paragraphs.len());
                    sec.paragraphs.splice(insert_at..insert_at, moved);
                    Ok(Some(insert_at))
                })
            }
            ReorderSource::TableRows {
                table_path,
                start_row,
                end_row,
            } => {
                let lo = start_row.min(end_row);
                let hi = start_row.max(end_row);
                let target = indicator.target_index;
                let dirty = DirtyRegion::Paragraph {
                    section: table_path.section,
                    paragraph: table_path.paragraph,
                };
                commit_editor_mutation(core, "DragReorderTableRows", dirty, |doc| {
                    let table = table_path.resolve_mut(doc).ok_or_else(|| {
                        Hwp2xError::InvalidIndex("Reorder target table missing".to_string())
                    })?;
                    if hi >= table.rows.len() {
                        return Err(Hwp2xError::InvalidIndex(
                            "Reorder table row range out of bounds".to_string(),
                        ));
                    }
                    let count = hi - lo + 1;
                    let moved: Vec<_> = table.rows.drain(lo..=hi).collect();
                    let insert_at = if target > hi {
                        target.saturating_sub(count)
                    } else {
                        target
                    }
                    .min(table.rows.len());
                    table.rows.splice(insert_at..insert_at, moved);
                    // Re-index every cell's logical `row` index cleanly after reorder.
                    for (r_idx, row) in table.rows.iter_mut().enumerate() {
                        for cell in &mut row.cells {
                            cell.row = r_idx as u16;
                        }
                    }
                    Ok(Some(insert_at))
                })
            }
        }
    }
}

fn validate_drop_slot(
    doc: &Document,
    source: &ReorderSource,
    target_slot: usize,
) -> (bool, String) {
    match source {
        ReorderSource::Paragraphs {
            section,
            start_para,
            end_para,
        } => {
            let lo = (*start_para).min(*end_para);
            let hi = (*start_para).max(*end_para);
            if target_slot >= lo && target_slot <= hi + 1 {
                return (false, "현재 위치와 동일".to_string());
            }
            let max_len = doc.sections.get(*section).map_or(0, |s| s.paragraphs.len());
            if target_slot > max_len {
                return (false, "유효하지 않은 문단 위치".to_string());
            }
            (true, format!("문단 {} 위치로 이동", target_slot + 1))
        }
        ReorderSource::TableRows {
            table_path,
            start_row,
            end_row,
        } => {
            let lo = (*start_row).min(*end_row);
            let hi = (*start_row).max(*end_row);
            if target_slot >= lo && target_slot <= hi + 1 {
                return (false, "현재 행 위치와 동일".to_string());
            }
            let Some(table) = table_path.resolve(doc) else {
                return (false, "표를 찾을 수 없음".to_string());
            };
            if target_slot > table.rows.len() {
                return (false, "유효하지 않은 행 위치".to_string());
            }
            // Reject dropping inside the interior of a vertically merged `row_span > 1` cell!
            let grid = CellOwnershipGrid::build(table);
            if boundary_splits_vertical_merge(&grid, target_slot) {
                return (
                    false,
                    "세로 병합된 셀 내부로는 행을 이동할 수 없습니다".to_string(),
                );
            }
            // Also reject dragging a partial slice of a vertical merge.
            if boundary_splits_vertical_merge(&grid, lo)
                || boundary_splits_vertical_merge(&grid, hi + 1)
            {
                return (
                    false,
                    "세로 병합된 셀의 일부 행만 이동할 수 없습니다".to_string(),
                );
            }
            (true, format!("{}행 위치로 이동", target_slot + 1))
        }
    }
}

/// Returns `true` if a horizontal boundary between `row_boundary - 1` and `row_boundary`
/// cuts across any cell with `row_span > 1`.
fn boundary_splits_vertical_merge(grid: &CellOwnershipGrid, row_boundary: usize) -> bool {
    if row_boundary == 0 || row_boundary >= grid.rows {
        return false;
    }
    for c in 0..grid.cols {
        if let (Some(above), Some(below)) = (
            grid.owner_of(row_boundary - 1, c),
            grid.owner_of(row_boundary, c),
        ) && above == below
        {
            return true;
        }
    }
    false
}
