//! SmartArt Matrix (2×2, 3×3, Titled Matrix), Pyramid (Segmented & Inverted with exact
//! trapezoid slicing), and 2/3/4-Set Venn Diagrams (translucent overlapping circles &
//! pole-of-inaccessibility intersection label placement).

use crate::paint::{
    BlendMode, FillRule, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand,
    SceneLayerTree, SemanticRole, StrokeStyle, VectorPath,
};
use crate::renderer::shapes::smartart::{
    SmartArtTheme, emit_centered_label, emit_label_at_point, emit_rounded_box, safe_rect,
    wrap_into_scene,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

// ─────────────────────────────────────────────────────────────────────────────
// Matrix Diagrams (2×2, 3×3, Titled Matrix)
// ─────────────────────────────────────────────────────────────────────────────

/// Matrix structural layout kind.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MatrixKind {
    #[default]
    Grid2x2,
    Grid3x3,
    TitledMatrix {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        column_headers: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        row_headers: Vec<String>,
        cols: usize,
        rows: usize,
    },
}

/// Content of a single Matrix quadrant / cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixCell {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
}

impl MatrixCell {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            color: None,
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// Layout configuration for Matrix diagrams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixConfig {
    pub kind: MatrixKind,
    pub padding_px: f64,
    pub gap_px: f64,
    pub header_height_px: f64,
    pub row_header_width_px: f64,
    pub corner_radius: f64,
}

impl Default for MatrixConfig {
    fn default() -> Self {
        Self {
            kind: MatrixKind::Grid2x2,
            padding_px: 16.0,
            gap_px: 10.0,
            header_height_px: 30.0,
            row_header_width_px: 84.0,
            corner_radius: 8.0,
        }
    }
}

/// Resolved placement for one Matrix cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixCellPlacement {
    pub row: usize,
    pub col: usize,
    pub index: usize,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub color: Option<PaintColor>,
    pub rect: RectPx,
}

/// Resolved placement of a matrix title / row header / column header banner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixHeaderPlacement {
    pub text: String,
    pub rect: RectPx,
}

/// Complete layout output of a Matrix diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixLayout {
    pub rows: usize,
    pub cols: usize,
    pub title_banner: Option<MatrixHeaderPlacement>,
    pub column_headers: Vec<MatrixHeaderPlacement>,
    pub row_headers: Vec<MatrixHeaderPlacement>,
    pub cells: Vec<MatrixCellPlacement>,
    pub bounds: RectPx,
}

/// Compute exact grid geometry for 2×2, 3×3, or Titled Matrix diagrams inside `bounds`.
pub fn layout_matrix(cells: &[MatrixCell], bounds: RectPx, config: &MatrixConfig) -> MatrixLayout {
    let pad = config.padding_px.max(0.0);
    let gap = config.gap_px.max(0.0);
    let inner_x = bounds.x + pad;
    let inner_y = bounds.y + pad;
    let inner_w = (bounds.width - pad * 2.0).max(1.0);
    let inner_h = (bounds.height - pad * 2.0).max(1.0);

    let (rows, cols, title_opt, col_hdr_texts, row_hdr_texts) = match &config.kind {
        MatrixKind::Grid2x2 => (2usize, 2usize, None, &[][..], &[][..]),
        MatrixKind::Grid3x3 => (3usize, 3usize, None, &[][..], &[][..]),
        MatrixKind::TitledMatrix {
            title,
            column_headers,
            row_headers,
            cols,
            rows,
        } => (
            (*rows).max(1),
            (*cols).max(1),
            title.as_deref(),
            column_headers.as_slice(),
            row_headers.as_slice(),
        ),
    };

    let mut grid_y = inner_y;
    let mut grid_h = inner_h;
    let mut grid_x = inner_x;
    let mut grid_w = inner_w;

    let title_banner = if let Some(title) = title_opt
        && !title.is_empty()
    {
        let th = config.header_height_px.min(grid_h * 0.22).max(18.0);
        let rect = safe_rect(inner_x, grid_y, inner_w, th);
        grid_y += th + gap;
        grid_h = (grid_h - th - gap).max(1.0);
        Some(MatrixHeaderPlacement {
            text: title.to_string(),
            rect,
        })
    } else {
        None
    };

    let has_row_hdrs = !row_hdr_texts.is_empty();
    let row_hdr_w = if has_row_hdrs {
        config.row_header_width_px.min(grid_w * 0.28).max(32.0)
    } else {
        0.0
    };
    if has_row_hdrs {
        grid_x += row_hdr_w + gap;
        grid_w = (grid_w - row_hdr_w - gap).max(1.0);
    }

    let has_col_hdrs = !col_hdr_texts.is_empty();
    let col_hdr_h = if has_col_hdrs {
        (config.header_height_px * 0.88)
            .min(grid_h * 0.20)
            .max(16.0)
    } else {
        0.0
    };
    let col_hdr_y = grid_y;
    if has_col_hdrs {
        grid_y += col_hdr_h + gap;
        grid_h = (grid_h - col_hdr_h - gap).max(1.0);
    }

    let cell_w = ((grid_w - gap * (cols.saturating_sub(1) as f64)) / (cols as f64)).max(1.0);
    let cell_h = ((grid_h - gap * (rows.saturating_sub(1) as f64)) / (rows as f64)).max(1.0);

    let mut column_headers = Vec::new();
    if has_col_hdrs {
        for c in 0..cols {
            let text = col_hdr_texts.get(c).cloned().unwrap_or_default();
            let cx = grid_x + (c as f64) * (cell_w + gap);
            column_headers.push(MatrixHeaderPlacement {
                text,
                rect: safe_rect(cx, col_hdr_y, cell_w, col_hdr_h),
            });
        }
    }

    let mut row_headers = Vec::new();
    if has_row_hdrs {
        for r in 0..rows {
            let text = row_hdr_texts.get(r).cloned().unwrap_or_default();
            let ry = grid_y + (r as f64) * (cell_h + gap);
            row_headers.push(MatrixHeaderPlacement {
                text,
                rect: safe_rect(inner_x, ry, row_hdr_w, cell_h),
            });
        }
    }

    let total_slots = rows * cols;
    let mut placed_cells = Vec::with_capacity(total_slots);
    for r in 0..rows {
        for c in 0..cols {
            let idx = r * cols + c;
            let cx = grid_x + (c as f64) * (cell_w + gap);
            let cy = grid_y + (r as f64) * (cell_h + gap);
            let (title, subtitle, color) = if let Some(cell) = cells.get(idx) {
                (cell.title.clone(), cell.subtitle.clone(), cell.color)
            } else {
                (String::new(), None, None)
            };
            placed_cells.push(MatrixCellPlacement {
                row: r,
                col: c,
                index: idx,
                title,
                subtitle,
                color,
                rect: safe_rect(cx, cy, cell_w, cell_h),
            });
        }
    }

    MatrixLayout {
        rows,
        cols,
        title_banner,
        column_headers,
        row_headers,
        cells: placed_cells,
        bounds,
    }
}

/// Lay out and render a Matrix diagram into a Paint IR v2 [`SceneLayerTree`].
pub fn render_matrix_to_scene(
    cells: &[MatrixCell],
    bounds: RectPx,
    config: &MatrixConfig,
    theme: &SmartArtTheme,
) -> (MatrixLayout, SceneLayerTree) {
    let layout = layout_matrix(cells, bounds, config);
    let mut cmds = Vec::with_capacity(layout.cells.len() * 4 + 12);
    let header_bg = theme.color_for_index(0).darken(0.18);
    let sub_header_bg = theme.color_for_index(0).lighten(0.72);
    let border = StrokeStyle::solid(theme.border_width);

    if let Some(title) = &layout.title_banner {
        emit_rounded_box(
            title.rect,
            config.corner_radius,
            PaintBrush::solid(header_bg),
            None,
            &mut cmds,
        );
        emit_centered_label(
            title.rect,
            &title.text,
            None,
            theme,
            theme.contrasting_text_color(header_bg),
            true,
            &mut cmds,
        );
    }

    for hdr in &layout.column_headers {
        emit_rounded_box(
            hdr.rect,
            config.corner_radius * 0.75,
            PaintBrush::solid(sub_header_bg),
            Some((StrokeStyle::solid(1.0), header_bg)),
            &mut cmds,
        );
        emit_centered_label(
            hdr.rect,
            &hdr.text,
            None,
            theme,
            theme.dark_text_color,
            true,
            &mut cmds,
        );
    }

    for hdr in &layout.row_headers {
        emit_rounded_box(
            hdr.rect,
            config.corner_radius * 0.75,
            PaintBrush::solid(sub_header_bg),
            Some((StrokeStyle::solid(1.0), header_bg)),
            &mut cmds,
        );
        emit_centered_label(
            hdr.rect,
            &hdr.text,
            None,
            theme,
            theme.dark_text_color,
            true,
            &mut cmds,
        );
    }

    for cell in &layout.cells {
        let fill = cell
            .color
            .unwrap_or_else(|| theme.color_for_index(cell.index));
        emit_rounded_box(
            cell.rect,
            config.corner_radius,
            PaintBrush::solid(fill),
            Some((border.clone(), theme.border_color)),
            &mut cmds,
        );
        emit_centered_label(
            cell.rect,
            &cell.title,
            cell.subtitle.as_deref(),
            theme,
            theme.contrasting_text_color(fill),
            true,
            &mut cmds,
        );
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-matrix",
        vec![LayerNode::leaf(cmds)],
    );
    (layout, scene)
}

// ─────────────────────────────────────────────────────────────────────────────
// Pyramid Diagrams (Segmented & Inverted with Exact Trapezoid Slicing)
// ─────────────────────────────────────────────────────────────────────────────

/// Pyramid orientation: apex at top (`Segmented`) or widest base at top (`Inverted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PyramidVariant {
    #[default]
    Segmented,
    Inverted,
}

/// Vertical band partitioning mode for pyramid slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PyramidSizingMode {
    /// Uniform vertical height per band (classic SmartArt segmented pyramid).
    #[default]
    EqualHeight,
    /// Analytical area slicing where each trapezoid's area is strictly proportional to `weight`.
    ProportionalArea,
}

/// Single horizontal band in a Pyramid SmartArt diagram (ordered top-to-bottom).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PyramidBand {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Positive weight used in [`PyramidSizingMode::ProportionalArea`].
    pub weight: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
}

impl PyramidBand {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            weight: 1.0,
            color: None,
        }
    }

    pub fn with_weight(mut self, weight: f64) -> Self {
        self.weight = weight.max(1e-6);
        self
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// Configuration for Pyramid layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PyramidConfig {
    pub variant: PyramidVariant,
    pub sizing_mode: PyramidSizingMode,
    pub padding_px: f64,
    /// Vertical gap in px separating adjacent pyramid bands (`0.0` for flush seamless slicing).
    pub band_gap_px: f64,
}

impl Default for PyramidConfig {
    fn default() -> Self {
        Self {
            variant: PyramidVariant::Segmented,
            sizing_mode: PyramidSizingMode::EqualHeight,
            padding_px: 16.0,
            band_gap_px: 4.0,
        }
    }
}

/// Exact trapezoid slice geometry for a single Pyramid band.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PyramidBandPlacement {
    pub index: usize,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub color: Option<PaintColor>,
    /// Clockwise trapezoid vertices `[top_left, top_right, bottom_right, bottom_left]`.
    pub vertices: [(f64, f64); 4],
    pub top_y: f64,
    pub bottom_y: f64,
    pub top_width: f64,
    pub bottom_width: f64,
    pub height: f64,
    /// Exact analytical trapezoid area `0.5 * (top_width + bottom_width) * height`.
    pub area: f64,
    pub label_rect: RectPx,
}

/// Complete layout output of a Pyramid diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PyramidLayout {
    pub variant: PyramidVariant,
    pub sizing_mode: PyramidSizingMode,
    pub full_triangle_area: f64,
    pub bands: Vec<PyramidBandPlacement>,
    pub bounds: RectPx,
}

/// Compute exact Segmented or Inverted Pyramid trapezoid slices inside `bounds`.
pub fn layout_pyramid(
    bands: &[PyramidBand],
    bounds: RectPx,
    config: &PyramidConfig,
) -> PyramidLayout {
    let pad = config.padding_px.max(0.0);
    let inner_x = bounds.x + pad;
    let inner_y = bounds.y + pad;
    let base_w = (bounds.width - pad * 2.0).max(1.0);
    let total_h = (bounds.height - pad * 2.0).max(1.0);
    let full_triangle_area = 0.5 * base_w * total_h;

    if bands.is_empty() {
        return PyramidLayout {
            variant: config.variant,
            sizing_mode: config.sizing_mode,
            full_triangle_area,
            bands: Vec::new(),
            bounds,
        };
    }

    let n = bands.len();
    let cx = inner_x + base_w * 0.5;

    // Compute exact normalized slice boundaries `ts[0..=n]` in `[0.0, 1.0]`.
    let mut ts = Vec::with_capacity(n + 1);
    ts.push(0.0_f64);
    match config.sizing_mode {
        PyramidSizingMode::EqualHeight => {
            for i in 1..=n {
                ts.push((i as f64) / (n as f64));
            }
        }
        PyramidSizingMode::ProportionalArea => {
            let weights: Vec<f64> = bands
                .iter()
                .map(|b| {
                    if b.weight.is_finite() && b.weight > 0.0 {
                        b.weight
                    } else {
                        1.0
                    }
                })
                .collect();
            let sum_w: f64 = weights.iter().sum::<f64>().max(1e-9);
            let mut cum = 0.0;
            for w in &weights {
                cum += *w;
                let f = (cum / sum_w).clamp(0.0, 1.0);
                let t = match config.variant {
                    PyramidVariant::Segmented => f.sqrt(),
                    PyramidVariant::Inverted => 1.0 - (1.0 - f).sqrt(),
                };
                ts.push(t);
            }
        }
    }

    let width_at_t = |t: f64| -> f64 {
        let clamped = t.clamp(0.0, 1.0);
        match config.variant {
            PyramidVariant::Segmented => base_w * clamped,
            PyramidVariant::Inverted => base_w * (1.0 - clamped),
        }
    };

    let raw_gap = config.band_gap_px.max(0.0);
    let mut placed = Vec::with_capacity(n);

    for (i, band) in bands.iter().enumerate() {
        let mut y_top = inner_y + ts[i] * total_h;
        let mut y_bot = inner_y + ts[i + 1] * total_h;
        let raw_h = (y_bot - y_top).max(0.0);
        // Apply symmetric gap inset along the exact pyramid slopes without inverting thin bands.
        let half_gap = (raw_gap * 0.5).min(raw_h * 0.25);
        if i > 0 {
            y_top += half_gap;
        }
        if i + 1 < n {
            y_bot -= half_gap;
        }
        let h = (y_bot - y_top).max(0.0);
        let t_top = ((y_top - inner_y) / total_h).clamp(0.0, 1.0);
        let t_bot = ((y_bot - inner_y) / total_h).clamp(0.0, 1.0);
        let w_top = width_at_t(t_top);
        let w_bot = width_at_t(t_bot);

        let tl = (cx - w_top * 0.5, y_top);
        let tr = (cx + w_top * 0.5, y_top);
        let br = (cx + w_bot * 0.5, y_bot);
        let bl = (cx - w_bot * 0.5, y_bot);
        let area = 0.5 * (w_top + w_bot) * h;

        let mid_w = 0.5 * (w_top + w_bot);
        let label_w = (mid_w * 0.78).max(16.0);
        let label_rect = safe_rect(cx - label_w * 0.5, y_top + 2.0, label_w, (h - 4.0).max(8.0));

        placed.push(PyramidBandPlacement {
            index: i,
            title: band.title.clone(),
            subtitle: band.subtitle.clone(),
            color: band.color,
            vertices: [tl, tr, br, bl],
            top_y: y_top,
            bottom_y: y_bot,
            top_width: w_top,
            bottom_width: w_bot,
            height: h,
            area,
            label_rect,
        });
    }

    PyramidLayout {
        variant: config.variant,
        sizing_mode: config.sizing_mode,
        full_triangle_area,
        bands: placed,
        bounds,
    }
}

/// Lay out and render a Segmented or Inverted Pyramid into a Paint IR v2 [`SceneLayerTree`].
pub fn render_pyramid_to_scene(
    bands: &[PyramidBand],
    bounds: RectPx,
    config: &PyramidConfig,
    theme: &SmartArtTheme,
) -> (PyramidLayout, SceneLayerTree) {
    let layout = layout_pyramid(bands, bounds, config);
    let mut cmds = Vec::with_capacity(layout.bands.len() * 4);
    let border = StrokeStyle::solid(theme.border_width);

    for band in &layout.bands {
        let fill = band
            .color
            .unwrap_or_else(|| theme.color_for_index(band.index));
        let path = VectorPath::from_polygon(&band.vertices, true);
        cmds.push(PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(fill),
        });
        if theme.border_width > 0.0 {
            cmds.push(PaintCommand::StrokePath {
                path,
                stroke: border.clone(),
                color: theme.border_color,
            });
        }
        emit_centered_label(
            band.label_rect,
            &band.title,
            band.subtitle.as_deref(),
            theme,
            theme.contrasting_text_color(fill),
            true,
            &mut cmds,
        );
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-pyramid",
        vec![LayerNode::leaf(cmds)],
    );
    (layout, scene)
}

// ─────────────────────────────────────────────────────────────────────────────
// 2 / 3 / 4-Set Venn Diagrams
// ─────────────────────────────────────────────────────────────────────────────

/// Input descriptor for a single set circle in a Venn diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VennSet {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
}

impl VennSet {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            color: None,
        }
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// Optional label placed inside a specific Venn intersection region identified by bitmask
/// (bit `i` = membership in set `i`, e.g., `0b011` = Set 0 ∩ Set 1, `0b111` = Set 0 ∩ Set 1 ∩ Set 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VennRegionLabel {
    pub mask: u8,
    pub text: String,
}

impl VennRegionLabel {
    pub fn new(mask: u8, text: impl Into<String>) -> Self {
        Self {
            mask,
            text: text.into(),
        }
    }
}

/// Configuration for 2/3/4-Set Venn Diagrams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VennConfig {
    pub padding_px: f64,
    /// Translucent circle fill alpha (`0..=255`, default `112` ≈ 44% opacity).
    pub fill_alpha: u8,
    pub stroke_width: f64,
    /// Distance of circle centers from the diagram centroid as a ratio of circle radius.
    pub center_offset_ratio: f64,
}

impl Default for VennConfig {
    fn default() -> Self {
        Self {
            padding_px: 18.0,
            fill_alpha: 112,
            stroke_width: 2.0,
            center_offset_ratio: 0.56,
        }
    }
}

/// Resolved geometry for a single circle in a Venn diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VennCirclePlacement {
    pub index: usize,
    pub label: String,
    pub cx: f64,
    pub cy: f64,
    pub radius: f64,
    pub color: PaintColor,
}

/// Resolved label placement inside a specific Venn set / intersection region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VennRegionPlacement {
    pub mask: u8,
    pub text: String,
    pub center: (f64, f64),
    pub clearance: f64,
}

/// Complete layout output of a Venn diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VennLayout {
    pub center: (f64, f64),
    pub circles: Vec<VennCirclePlacement>,
    pub exclusive_labels: Vec<VennRegionPlacement>,
    pub intersection_labels: Vec<VennRegionPlacement>,
    pub bounds: RectPx,
}

/// Test whether point `pt` lies strictly inside `circle`.
pub fn point_in_venn_circle(pt: (f64, f64), circle: &VennCirclePlacement) -> bool {
    let dx = pt.0 - circle.cx;
    let dy = pt.1 - circle.cy;
    dx * dx + dy * dy < circle.radius * circle.radius
}

/// Compute the bitmask of all Venn circles containing `pt` (bit `i` set iff `pt` is inside circle `i`).
pub fn venn_membership_mask(pt: (f64, f64), circles: &[VennCirclePlacement]) -> u8 {
    let mut mask = 0u8;
    for (i, c) in circles.iter().take(8).enumerate() {
        if point_in_venn_circle(pt, c) {
            mask |= 1u8 << i;
        }
    }
    mask
}

/// Deterministically locate the maximum-clearance interior point (pole of inaccessibility)
/// for every non-empty circle-membership bitmask via a fine deterministic grid sweep.
fn sample_venn_region_poles(circles: &[VennCirclePlacement]) -> BTreeMap<u8, ((f64, f64), f64)> {
    let mut best: BTreeMap<u8, ((f64, f64), f64)> = BTreeMap::new();
    if circles.is_empty() {
        return best;
    }

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for c in circles {
        min_x = min_x.min(c.cx - c.radius);
        min_y = min_y.min(c.cy - c.radius);
        max_x = max_x.max(c.cx + c.radius);
        max_y = max_y.max(c.cy + c.radius);
    }

    const GRID: usize = 60;
    let dx = (max_x - min_x) / (GRID as f64);
    let dy = (max_y - min_y) / (GRID as f64);

    for gy in 0..=GRID {
        let y = min_y + (gy as f64) * dy;
        for gx in 0..=GRID {
            let x = min_x + (gx as f64) * dx;
            let mut mask = 0u8;
            let mut min_clearance = f64::INFINITY;
            for (i, c) in circles.iter().take(8).enumerate() {
                let dist = (x - c.cx).hypot(y - c.cy);
                let signed = c.radius - dist;
                if signed > 0.0 {
                    mask |= 1u8 << i;
                }
                min_clearance = min_clearance.min(signed.abs());
            }
            if mask == 0 {
                continue;
            }
            let replace = match best.get(&mask) {
                Some(&(_, cur_clear)) => min_clearance > cur_clear,
                None => true,
            };
            if replace {
                best.insert(mask, ((x, y), min_clearance));
            }
        }
    }
    best
}

/// Compute exact 2-, 3-, or 4-Set (and general N-set) Venn circle & intersection label geometry.
pub fn layout_venn(
    sets: &[VennSet],
    region_labels: &[VennRegionLabel],
    bounds: RectPx,
    config: &VennConfig,
    theme: &SmartArtTheme,
) -> VennLayout {
    let pad = config.padding_px.max(4.0);
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    let half_w = (bounds.width * 0.5 - pad).max(12.0);
    let half_h = (bounds.height * 0.5 - pad).max(12.0);

    if sets.is_empty() {
        return VennLayout {
            center: (cx, cy),
            circles: Vec::new(),
            exclusive_labels: Vec::new(),
            intersection_labels: Vec::new(),
            bounds,
        };
    }

    let n = sets.len();
    let ratio = config.center_offset_ratio.clamp(0.32, 0.78);
    let mut circles = Vec::with_capacity(n);

    match n {
        1 => {
            let r = half_w.min(half_h);
            let color = sets[0].color.unwrap_or_else(|| theme.color_for_index(0));
            circles.push(VennCirclePlacement {
                index: 0,
                label: sets[0].label.clone(),
                cx,
                cy,
                radius: r,
                color,
            });
        }
        2 => {
            let r = half_h.min(half_w / (1.0 + ratio));
            let offset = r * ratio;
            for (i, set) in sets.iter().enumerate() {
                let sign = if i == 0 { -1.0 } else { 1.0 };
                let color = set.color.unwrap_or_else(|| theme.color_for_index(i));
                circles.push(VennCirclePlacement {
                    index: i,
                    label: set.label.clone(),
                    cx: cx + sign * offset,
                    cy,
                    radius: r,
                    color,
                });
            }
        }
        3 => {
            let r = half_w.min(half_h) / (1.0 + ratio);
            let offset = r * ratio;
            // Equilateral triad: Top (-90°), Bottom-Left (150°), Bottom-Right (30°).
            let angles = [-FRAC_PI_2, 5.0 * PI / 6.0, PI / 6.0];
            // Shift slightly downward to optically center the equilateral triangle vertically.
            let opt_cy = cy + offset * 0.14;
            for (i, set) in sets.iter().enumerate() {
                let a = angles[i];
                let color = set.color.unwrap_or_else(|| theme.color_for_index(i));
                circles.push(VennCirclePlacement {
                    index: i,
                    label: set.label.clone(),
                    cx: cx + offset * a.cos(),
                    cy: opt_cy + offset * a.sin(),
                    radius: r,
                    color,
                });
            }
        }
        4 => {
            let r4_ratio = ratio.min(0.62);
            let r = half_w.min(half_h) / (1.0 + r4_ratio);
            let offset = r * r4_ratio;
            // Symmetric 4-circle diamond/square arrangement guaranteeing central 4-way overlap
            // and all adjacent pairwise overlaps.
            let angles = [-3.0 * FRAC_PI_4, -FRAC_PI_4, FRAC_PI_4, 3.0 * FRAC_PI_4];
            for (i, set) in sets.iter().enumerate() {
                let a = angles[i];
                let color = set.color.unwrap_or_else(|| theme.color_for_index(i));
                circles.push(VennCirclePlacement {
                    index: i,
                    label: set.label.clone(),
                    cx: cx + offset * a.cos(),
                    cy: cy + offset * a.sin(),
                    radius: r,
                    color,
                });
            }
        }
        _ => {
            let rn_ratio = ratio.min(0.58);
            let r = half_w.min(half_h) / (1.0 + rn_ratio);
            let offset = r * rn_ratio;
            let step = TAU / (n as f64);
            for (i, set) in sets.iter().enumerate() {
                let a = -FRAC_PI_2 + (i as f64) * step;
                let color = set.color.unwrap_or_else(|| theme.color_for_index(i));
                circles.push(VennCirclePlacement {
                    index: i,
                    label: set.label.clone(),
                    cx: cx + offset * a.cos(),
                    cy: cy + offset * a.sin(),
                    radius: r,
                    color,
                });
            }
        }
    }

    let poles = sample_venn_region_poles(&circles);
    let mut exclusive_labels = Vec::with_capacity(circles.len());
    for (i, c) in circles.iter().enumerate() {
        let mask = if i < 8 { 1u8 << i } else { 0 };
        let (pt, clearance) = poles.get(&mask).copied().unwrap_or(((c.cx, c.cy), 0.0));
        exclusive_labels.push(VennRegionPlacement {
            mask,
            text: c.label.clone(),
            center: pt,
            clearance,
        });
    }

    let mut intersection_labels = Vec::with_capacity(region_labels.len());
    for rl in region_labels {
        if rl.mask == 0 || rl.text.is_empty() {
            continue;
        }
        let (pt, clearance) = if let Some(&found) = poles.get(&rl.mask) {
            found
        } else {
            // Fallback centroid of the circles referenced by `rl.mask`.
            let mut sx = 0.0;
            let mut sy = 0.0;
            let mut count = 0.0;
            for (i, c) in circles.iter().take(8).enumerate() {
                if (rl.mask & (1u8 << i)) != 0 {
                    sx += c.cx;
                    sy += c.cy;
                    count += 1.0;
                }
            }
            if count > 0.0 {
                ((sx / count, sy / count), 0.0)
            } else {
                ((cx, cy), 0.0)
            }
        };
        intersection_labels.push(VennRegionPlacement {
            mask: rl.mask,
            text: rl.text.clone(),
            center: pt,
            clearance,
        });
    }

    VennLayout {
        center: (cx, cy),
        circles,
        exclusive_labels,
        intersection_labels,
        bounds,
    }
}

/// Lay out and render a translucent 2/3/4-Set Venn Diagram into a Paint IR v2 [`SceneLayerTree`].
pub fn render_venn_to_scene(
    sets: &[VennSet],
    region_labels: &[VennRegionLabel],
    bounds: RectPx,
    config: &VennConfig,
    theme: &SmartArtTheme,
) -> (VennLayout, SceneLayerTree) {
    let layout = layout_venn(sets, region_labels, bounds, config, theme);
    let mut fill_cmds = Vec::with_capacity(layout.circles.len() * 2);
    let stroke = StrokeStyle::solid(config.stroke_width.max(0.5));

    // Emit translucent circle fills first, then crisp opaque outlines so overlap boundaries stay sharp.
    for c in &layout.circles {
        fill_cmds.push(PaintCommand::DrawEllipse {
            cx: c.cx,
            cy: c.cy,
            rx: c.radius,
            ry: c.radius,
            fill: Some(PaintBrush::solid(c.color.with_alpha(config.fill_alpha))),
            stroke: None,
        });
    }
    for c in &layout.circles {
        fill_cmds.push(PaintCommand::DrawEllipse {
            cx: c.cx,
            cy: c.cy,
            rx: c.radius,
            ry: c.radius,
            fill: None,
            stroke: Some((stroke.clone(), c.color.darken(0.15))),
        });
    }

    let mut label_cmds =
        Vec::with_capacity(layout.exclusive_labels.len() + layout.intersection_labels.len());
    let ref_r = layout.circles.first().map_or(40.0, |c| c.radius);

    for ex in &layout.exclusive_labels {
        let max_w = (ex.clearance * 1.9).max(ref_r * 0.65);
        emit_label_at_point(
            ex.center.0,
            ex.center.1,
            max_w,
            &ex.text,
            theme,
            theme.dark_text_color,
            true,
            &mut label_cmds,
        );
    }

    for inter in &layout.intersection_labels {
        let max_w = (inter.clearance * 1.9).max(ref_r * 0.45);
        emit_label_at_point(
            inter.center.0,
            inter.center.1,
            max_w,
            &inter.text,
            theme,
            theme.dark_text_color,
            false,
            &mut label_cmds,
        );
    }

    let circles_group = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: true,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some("venn-circles".to_string()),
            z_order: 0,
            ..GroupMetadata::default()
        }),
        children: vec![LayerNode::leaf(fill_cmds)],
    };
    let labels_group = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some("venn-labels".to_string()),
            z_order: 1,
            ..GroupMetadata::default()
        }),
        children: vec![LayerNode::leaf(label_cmds)],
    };

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-venn",
        vec![circles_group, labels_group],
    );
    (layout, scene)
}
