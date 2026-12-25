//! Ruled-table grid inference (with merged cells `row_span`/`col_span`, per-edge border styles,
//! and cell fills), multi-column newspaper layout detection via vertical gutter projection, and
//! multi-page running header/footer band detection.

use crate::model::{BorderEdge, BorderLineKind};
use crate::pdf_import::content::{PdfFilledRect, PdfLineSegment, PdfPageContent, PdfTextRun};
use crate::units::{ColorRef, HwpUnit};
use std::collections::{HashMap, HashSet, VecDeque};

/// Single horizontal visual text line clustered from same-baseline runs.
#[derive(Debug, Clone)]
pub struct TextLine {
    pub y_top: f64,
    pub x_min: f64,
    pub x_max: f64,
    pub max_font_size: f64,
    pub all_bold: bool,
    pub rotation_deg: f64,
    pub runs: Vec<PdfTextRun>,
}

impl TextLine {
    pub fn plain_text(&self) -> String {
        let mut s = String::new();
        for (i, r) in self.runs.iter().enumerate() {
            if i > 0 {
                let prev = &self.runs[i - 1];
                let gap = r.x - (prev.x + prev.width);
                if gap > r.font_size.min(prev.font_size) * 0.22
                    && !s.ends_with(' ')
                    && !r.text.starts_with(' ')
                {
                    s.push(' ');
                }
            }
            s.push_str(&r.text);
        }
        s.trim().to_string()
    }
}

/// Cluster positioned text runs into visual horizontal (or same-angle) text lines.
pub fn cluster_runs_into_lines(runs: &[PdfTextRun]) -> Vec<TextLine> {
    if runs.is_empty() {
        return Vec::new();
    }
    let mut sorted = runs.to_vec();
    sorted.sort_by(|a, b| {
        a.y_top
            .total_cmp(&b.y_top)
            .then_with(|| a.x.total_cmp(&b.x))
    });

    let mut lines: Vec<TextLine> = Vec::new();
    for run in sorted {
        let mut placed = false;
        // Search recent lines with matching rotation & baseline proximity (handles multi-column
        // interleaved Y order as well as normal single-column lines)
        for existing in lines.iter_mut().rev().take(8) {
            let tol = (existing.max_font_size.max(run.font_size) * 0.35).max(2.5);
            let same_rot = (existing.rotation_deg - run.rotation_deg).abs() <= 5.0;
            if same_rot && (run.y_top - existing.y_top).abs() <= tol {
                existing.x_min = existing.x_min.min(run.x);
                existing.x_max = existing.x_max.max(run.x + run.width);
                existing.max_font_size = existing.max_font_size.max(run.font_size);
                existing.all_bold = existing.all_bold && run.bold;
                existing.runs.push(run.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            lines.push(TextLine {
                y_top: run.y_top,
                x_min: run.x,
                x_max: run.x + run.width,
                max_font_size: run.font_size,
                all_bold: run.bold,
                rotation_deg: run.rotation_deg,
                runs: vec![run],
            });
        }
    }

    for line in &mut lines {
        line.runs.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
    lines.sort_by(|a, b| {
        a.y_top
            .total_cmp(&b.y_top)
            .then_with(|| a.x_min.total_cmp(&b.x_min))
    });
    lines
}

/// Detected stroke edge metadata on a table grid boundary.
#[derive(Debug, Clone, Copy)]
pub struct DetectedEdge {
    pub line_width_pt: f64,
    pub color: ColorRef,
}

impl DetectedEdge {
    pub fn to_border_edge(self) -> BorderEdge {
        BorderEdge {
            kind: BorderLineKind::Solid,
            width: HwpUnit::from_pt(self.line_width_pt.clamp(0.25, 6.0)),
            color: self.color,
        }
    }
}

/// One resolved (possibly merged) cell inside a detected table grid.
#[derive(Debug, Clone)]
pub struct MergedCellSpec {
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub left: Option<DetectedEdge>,
    pub right: Option<DetectedEdge>,
    pub top: Option<DetectedEdge>,
    pub bottom: Option<DetectedEdge>,
    pub bg_color: Option<ColorRef>,
}

/// Detected rectangular table grid with row/col axes and merged cell topology.
#[derive(Debug, Clone)]
pub struct DetectedGrid {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub cells: Vec<MergedCellSpec>,
    /// Lookup from atomic `(row, col)` to index in `self.cells`.
    pub owner: Vec<Vec<usize>>,
}

impl DetectedGrid {
    pub fn row_count(&self) -> usize {
        self.ys.len().saturating_sub(1)
    }

    pub fn col_count(&self) -> usize {
        self.xs.len().saturating_sub(1)
    }

    pub fn min_x(&self) -> f64 {
        *self.xs.first().unwrap_or(&0.0)
    }

    pub fn max_x(&self) -> f64 {
        *self.xs.last().unwrap_or(&0.0)
    }

    pub fn min_y(&self) -> f64 {
        *self.ys.first().unwrap_or(&0.0)
    }

    pub fn max_y(&self) -> f64 {
        *self.ys.last().unwrap_or(&0.0)
    }
}

#[derive(Clone, Copy)]
struct HSeg {
    y: f64,
    x0: f64,
    x1: f64,
    width: f64,
    color: ColorRef,
}

#[derive(Clone, Copy)]
struct VSeg {
    x: f64,
    y0: f64,
    y1: f64,
    width: f64,
    color: ColorRef,
}

/// Detect grid-aligned horizontal & vertical ruled lines, infer merged cells (`row_span`, `col_span`),
/// and resolve per-edge borders and cell background fills.
pub fn detect_table_grids(
    segments: &[PdfLineSegment],
    filled_rects: &[PdfFilledRect],
) -> Vec<DetectedGrid> {
    let mut raw_h = Vec::new();
    let mut raw_v = Vec::new();

    for seg in segments {
        let dx = (seg.x2 - seg.x1).abs();
        let dy = (seg.y2 - seg.y1).abs();
        if dy <= 1.5 && dx >= 8.0 {
            raw_h.push(HSeg {
                y: (seg.y1 + seg.y2) * 0.5,
                x0: seg.x1.min(seg.x2),
                x1: seg.x1.max(seg.x2),
                width: seg.line_width,
                color: seg.color,
            });
        } else if dx <= 1.5 && dy >= 6.0 {
            raw_v.push(VSeg {
                x: (seg.x1 + seg.x2) * 0.5,
                y0: seg.y1.min(seg.y2),
                y1: seg.y1.max(seg.y2),
                width: seg.line_width,
                color: seg.color,
            });
        }
    }

    if raw_h.len() < 2 || raw_v.len() < 2 {
        return Vec::new();
    }

    // Merge collinear overlapping/touching horizontal segments.
    raw_h.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x0.total_cmp(&b.x0)));
    let mut h_merged: Vec<HSeg> = Vec::new();
    for s in raw_h {
        if let Some(last) = h_merged.last_mut()
            && (s.y - last.y).abs() <= 2.0
            && s.x0 <= last.x1 + 3.0
        {
            last.x1 = last.x1.max(s.x1);
            last.y = (last.y + s.y) * 0.5;
            last.width = last.width.max(s.width);
            continue;
        }
        h_merged.push(s);
    }

    // Merge collinear overlapping/touching vertical segments.
    raw_v.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y0.total_cmp(&b.y0)));
    let mut v_merged: Vec<VSeg> = Vec::new();
    for s in raw_v {
        if let Some(last) = v_merged.last_mut()
            && (s.x - last.x).abs() <= 2.0
            && s.y0 <= last.y1 + 3.0
        {
            last.y1 = last.y1.max(s.y1);
            last.x = (last.x + s.x) * 0.5;
            last.width = last.width.max(s.width);
            continue;
        }
        v_merged.push(s);
    }

    // Connected components over H + V intersection graph.
    let h_len = h_merged.len();
    let v_len = v_merged.len();
    let total = h_len + v_len;
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); total];
    let tol = 3.5;

    for (hi, hs) in h_merged.iter().enumerate() {
        for (vi, vs) in v_merged.iter().enumerate() {
            if vs.x >= hs.x0 - tol
                && vs.x <= hs.x1 + tol
                && hs.y >= vs.y0 - tol
                && hs.y <= vs.y1 + tol
            {
                adj[hi].push(h_len + vi);
                adj[h_len + vi].push(hi);
            }
        }
    }

    let mut visited = vec![false; total];
    let mut grids = Vec::new();

    for start in 0..total {
        if visited[start] || adj[start].is_empty() {
            continue;
        }
        let mut queue = VecDeque::new();
        queue.push_back(start);
        visited[start] = true;
        let mut comp_h: Vec<HSeg> = Vec::new();
        let mut comp_v: Vec<VSeg> = Vec::new();

        while let Some(node) = queue.pop_front() {
            if node < h_len {
                comp_h.push(h_merged[node]);
            } else {
                comp_v.push(v_merged[node - h_len]);
            }
            for &nxt in &adj[node] {
                if !visited[nxt] {
                    visited[nxt] = true;
                    queue.push_back(nxt);
                }
            }
        }

        let xs = dedup_coords(comp_v.iter().map(|v| v.x).collect(), 3.0);
        let ys = dedup_coords(comp_h.iter().map(|h| h.y).collect(), 3.0);
        if xs.len() >= 2 && ys.len() >= 2 {
            let cols = xs.len() - 1;
            let rows = ys.len() - 1;
            let w = xs[xs.len() - 1] - xs[0];
            let h = ys[ys.len() - 1] - ys[0];
            // Require at least 2 atomic cells (distinguishes a table grid from a single-cell box)
            if rows * cols >= 2 && w >= 24.0 && h >= 12.0 {
                let grid = build_merged_grid(xs, ys, &comp_h, &comp_v, filled_rects);
                grids.push(grid);
            }
        }
    }

    grids.sort_by(|a, b| a.min_y().total_cmp(&b.min_y()));
    grids
}

fn build_merged_grid(
    xs: Vec<f64>,
    ys: Vec<f64>,
    comp_h: &[HSeg],
    comp_v: &[VSeg],
    filled_rects: &[PdfFilledRect],
) -> DetectedGrid {
    let rows = ys.len() - 1;
    let cols = xs.len() - 1;
    let axis_tol = 3.5;

    // 1. Determine edge presence along every atomic grid boundary.
    let mut h_walls: Vec<Vec<Option<DetectedEdge>>> = vec![vec![None; cols]; rows + 1];
    for r in 0..=rows {
        let y = ys[r];
        for c in 0..cols {
            let x0 = xs[c];
            let x1 = xs[c + 1];
            let span = (x1 - x0).max(1.0);
            let mut covered = 0.0f64;
            let mut best_edge: Option<DetectedEdge> = None;
            for hs in comp_h {
                if (hs.y - y).abs() <= axis_tol {
                    let ov = (hs.x1.min(x1) - hs.x0.max(x0)).max(0.0);
                    if ov > 0.0 {
                        covered += ov;
                        best_edge = Some(DetectedEdge {
                            line_width_pt: hs.width,
                            color: hs.color,
                        });
                    }
                }
            }
            if covered >= span * 0.55 {
                h_walls[r][c] = best_edge;
            }
        }
    }

    let mut v_walls: Vec<Vec<Option<DetectedEdge>>> = vec![vec![None; cols + 1]; rows];
    for r in 0..rows {
        let y0 = ys[r];
        let y1 = ys[r + 1];
        let span = (y1 - y0).max(1.0);
        for c in 0..=cols {
            let x = xs[c];
            let mut covered = 0.0f64;
            let mut best_edge: Option<DetectedEdge> = None;
            for vs in comp_v {
                if (vs.x - x).abs() <= axis_tol {
                    let ov = (vs.y1.min(y1) - vs.y0.max(y0)).max(0.0);
                    if ov > 0.0 {
                        covered += ov;
                        best_edge = Some(DetectedEdge {
                            line_width_pt: vs.width,
                            color: vs.color,
                        });
                    }
                }
            }
            if covered >= span * 0.55 {
                v_walls[r][c] = best_edge;
            }
        }
    }

    // 2. Infer rectangular merged cells (`col_span`, `row_span`) by checking missing interior dividers.
    let mut owner: Vec<Vec<Option<usize>>> = vec![vec![None; cols]; rows];
    let mut cells: Vec<MergedCellSpec> = Vec::new();

    for r in 0..rows {
        for c in 0..cols {
            if owner[r][c].is_some() {
                continue;
            }
            // Expand right while no vertical divider exists between `(r, c + cs - 1)` and `(r, c + cs)`
            let mut col_span = 1usize;
            while c + col_span < cols
                && owner[r][c + col_span].is_none()
                && v_walls[r][c + col_span].is_none()
            {
                col_span += 1;
            }

            // Expand downward while entire horizontal boundary below is open and interior stays undivided
            let mut row_span = 1usize;
            while r + row_span < rows {
                let next_r = r + row_span;
                let horiz_open = (c..c + col_span)
                    .all(|cc| owner[next_r][cc].is_none() && h_walls[next_r][cc].is_none());
                let interior_vert_open =
                    ((c + 1)..(c + col_span)).all(|cc| v_walls[next_r][cc].is_none());
                // Also ensure left & right outer edges don't expand past a merge boundary asymmetrically
                let left_closed = c == 0 || v_walls[next_r][c].is_some();
                let right_closed =
                    (c + col_span == cols) || v_walls[next_r][c + col_span].is_some();
                if horiz_open && interior_vert_open && left_closed && right_closed {
                    row_span += 1;
                } else {
                    break;
                }
            }

            let cell_idx = cells.len();
            for owner_row in owner.iter_mut().skip(r).take(row_span) {
                for slot in owner_row.iter_mut().skip(c).take(col_span) {
                    *slot = Some(cell_idx);
                }
            }

            let x0 = xs[c];
            let x1 = xs[c + col_span];
            let y0 = ys[r];
            let y1 = ys[r + row_span];
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;

            let bg_color = filled_rects.iter().find_map(|fr| {
                if fr.width >= 6.0
                    && fr.height >= 6.0
                    && cx >= fr.x
                    && cx <= fr.x + fr.width
                    && cy >= fr.y_top
                    && cy <= fr.y_top + fr.height
                    && fr.color != ColorRef::WHITE
                {
                    Some(fr.color)
                } else {
                    None
                }
            });

            let left = (r..r + row_span).find_map(|rr| v_walls[rr][c]);
            let right = (r..r + row_span).find_map(|rr| v_walls[rr][c + col_span]);
            let top = (c..c + col_span).find_map(|cc| h_walls[r][cc]);
            let bottom = (c..c + col_span).find_map(|cc| h_walls[r + row_span][cc]);

            cells.push(MergedCellSpec {
                row: r,
                col: c,
                row_span,
                col_span,
                x0,
                y0,
                x1,
                y1,
                left,
                right,
                top,
                bottom,
                bg_color,
            });
        }
    }

    let resolved_owner: Vec<Vec<usize>> = owner
        .into_iter()
        .map(|row| row.into_iter().map(|o| o.unwrap_or(0)).collect())
        .collect();

    DetectedGrid {
        xs,
        ys,
        cells,
        owner: resolved_owner,
    }
}

fn dedup_coords(mut vals: Vec<f64>, tol: f64) -> Vec<f64> {
    vals.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = Vec::new();
    for v in vals {
        if let Some(last) = out.last_mut()
            && (v - *last).abs() <= tol
        {
            *last = (*last + v) * 0.5;
            continue;
        }
        out.push(v);
    }
    out
}

pub fn find_interval(edges: &[f64], v: f64, tol: f64) -> Option<usize> {
    if edges.len() < 2 {
        return None;
    }
    (0..edges.len() - 1).find(|&i| v >= edges[i] - tol && v <= edges[i + 1] + tol)
}

// ============================================================================
// Multi-Column Newspaper Layout Detection (Vertical Gutter Projection)
// ============================================================================

/// A contiguous reading-order segment of lines belonging to either a full-width band
/// or a single column inside a multi-column region.
#[derive(Debug, Clone)]
pub struct ColumnRegion {
    pub lines: Vec<TextLine>,
    /// True if this region starts a new column after a previous column in the same band.
    pub starts_new_column: bool,
    /// Bounding X-range `[x_min, x_max]` of this column (for alignment/indent calculations).
    pub col_x_min: f64,
    pub col_x_max: f64,
}

/// Result of multi-column analysis on a page's text lines.
#[derive(Debug, Clone)]
pub struct PageColumnLayout {
    pub regions: Vec<ColumnRegion>,
    pub max_columns: u16,
    pub gutter_pt: f64,
}

/// Detect multi-column newspaper layouts via vertical gutter projection and reorder lines
/// into natural column-by-column reading order (splitting mixed-column baseline lines if needed).
pub fn detect_and_order_columns(runs: &[PdfTextRun], page_width_pt: f64) -> PageColumnLayout {
    let horizontal_runs: Vec<PdfTextRun> = runs
        .iter()
        .filter(|r| r.rotation_deg.abs() <= 15.0 && !r.text.trim().is_empty())
        .cloned()
        .collect();
    if horizontal_runs.is_empty() {
        return PageColumnLayout {
            regions: Vec::new(),
            max_columns: 1,
            gutter_pt: 0.0,
        };
    }

    let content_left = horizontal_runs
        .iter()
        .map(|r| r.x)
        .fold(f64::INFINITY, f64::min);
    let content_right = horizontal_runs
        .iter()
        .map(|r| r.x + r.width)
        .fold(f64::NEG_INFINITY, f64::max);
    let content_w = (content_right - content_left).max(1.0);

    // Check for vertical gutter(s) over non-spanning runs (runs narrower than 55% of content width).
    let narrow_runs: Vec<&PdfTextRun> = horizontal_runs
        .iter()
        .filter(|r| r.width < content_w * 0.55)
        .collect();

    if narrow_runs.len() < 4 || content_w < 180.0 {
        let lines = cluster_runs_into_lines(&horizontal_runs);
        return PageColumnLayout {
            regions: vec![ColumnRegion {
                lines,
                starts_new_column: false,
                col_x_min: content_left,
                col_x_max: content_right,
            }],
            max_columns: 1,
            gutter_pt: 0.0,
        };
    }

    let gutters = find_vertical_gutters(&narrow_runs, content_left, content_right);
    if gutters.is_empty() {
        let lines = cluster_runs_into_lines(&horizontal_runs);
        return PageColumnLayout {
            regions: vec![ColumnRegion {
                lines,
                starts_new_column: false,
                col_x_min: content_left,
                col_x_max: content_right,
            }],
            max_columns: 1,
            gutter_pt: 0.0,
        };
    }

    // Build column X intervals from gutter midpoints.
    let mut col_bounds: Vec<(f64, f64)> = Vec::with_capacity(gutters.len() + 1);
    let mut prev_x = content_left - 2.0;
    for &(g_start, g_end) in &gutters {
        let mid = (g_start + g_end) * 0.5;
        col_bounds.push((prev_x, mid));
        prev_x = mid;
    }
    col_bounds.push((prev_x, content_right + 2.0));
    let avg_gutter = gutters.iter().map(|&(a, b)| b - a).sum::<f64>() / gutters.len() as f64;

    // Separate full-width spanning runs (crossing a gutter) from column-contained runs.
    let mut spanning_runs: Vec<PdfTextRun> = Vec::new();
    let mut col_runs_all: Vec<(usize, PdfTextRun)> = Vec::new();

    for r in &horizontal_runs {
        let r0 = r.x;
        let r1 = r.x + r.width;
        let crosses_gutter = gutters.iter().any(|&(g0, g1)| {
            let mid = (g0 + g1) * 0.5;
            r0 < mid - 2.0 && r1 > mid + 2.0
        });
        if crosses_gutter {
            spanning_runs.push(r.clone());
        } else {
            let cx = (r0 + r1) * 0.5;
            let col_idx = col_bounds
                .iter()
                .position(|&(c0, c1)| cx >= c0 && cx <= c1)
                .unwrap_or(0);
            col_runs_all.push((col_idx, r.clone()));
        }
    }

    // Verify at least 2 distinct columns have >= 2 lines with overlapping Y intervals.
    let mut col_y_ranges: Vec<(usize, f64, f64)> = Vec::new();
    for ci in 0..col_bounds.len() {
        let rs: Vec<PdfTextRun> = col_runs_all
            .iter()
            .filter(|(c, _)| *c == ci)
            .map(|(_, r)| r.clone())
            .collect();
        let ls = cluster_runs_into_lines(&rs);
        if ls.len() >= 2 {
            let y0 = ls.first().map(|l| l.y_top).unwrap_or(0.0);
            let y1 = ls.last().map(|l| l.y_top).unwrap_or(0.0);
            col_y_ranges.push((ls.len(), y0, y1));
        }
    }
    let has_side_by_side = col_y_ranges.len() >= 2
        && col_y_ranges.windows(2).any(|w| {
            let ov = w[0].2.min(w[1].2) - w[0].1.max(w[1].1);
            ov >= 10.0
        });

    if !has_side_by_side {
        let lines = cluster_runs_into_lines(&horizontal_runs);
        return PageColumnLayout {
            regions: vec![ColumnRegion {
                lines,
                starts_new_column: false,
                col_x_min: content_left,
                col_x_max: content_right,
            }],
            max_columns: 1,
            gutter_pt: 0.0,
        };
    }

    // Partition page vertically into bands separated by full-width spanning lines.
    let span_lines = cluster_runs_into_lines(&spanning_runs);
    let mut regions: Vec<ColumnRegion> = Vec::new();
    let mut band_y_start = f64::NEG_INFINITY;

    let emit_column_band = |y_lo: f64,
                            y_hi: f64,
                            col_runs_all: &[(usize, PdfTextRun)],
                            col_bounds: &[(f64, f64)],
                            out: &mut Vec<ColumnRegion>| {
        let mut emitted_in_band = 0usize;
        for (ci, &(cx0, cx1)) in col_bounds.iter().enumerate() {
            let runs_in_col: Vec<PdfTextRun> = col_runs_all
                .iter()
                .filter(|(c, r)| *c == ci && r.y_top > y_lo && r.y_top < y_hi)
                .map(|(_, r)| r.clone())
                .collect();
            if runs_in_col.is_empty() {
                continue;
            }
            let lines = cluster_runs_into_lines(&runs_in_col);
            if !lines.is_empty() {
                out.push(ColumnRegion {
                    lines,
                    starts_new_column: emitted_in_band > 0,
                    col_x_min: cx0.max(0.0),
                    col_x_max: cx1.min(page_width_pt),
                });
                emitted_in_band += 1;
            }
        }
    };

    for sp_line in span_lines {
        emit_column_band(
            band_y_start,
            sp_line.y_top - 1.0,
            &col_runs_all,
            &col_bounds,
            &mut regions,
        );
        band_y_start = sp_line.y_top + 1.0;
        regions.push(ColumnRegion {
            lines: vec![sp_line],
            starts_new_column: false,
            col_x_min: content_left,
            col_x_max: content_right,
        });
    }
    emit_column_band(
        band_y_start,
        f64::INFINITY,
        &col_runs_all,
        &col_bounds,
        &mut regions,
    );

    PageColumnLayout {
        regions,
        max_columns: col_bounds.len().min(4) as u16,
        gutter_pt: avg_gutter.clamp(8.0, 72.0),
    }
}

/// Find clear vertical gutters (at least 10pt wide) via 1pt horizontal occupancy projection.
fn find_vertical_gutters(
    runs: &[&PdfTextRun],
    content_left: f64,
    content_right: f64,
) -> Vec<(f64, f64)> {
    let width = (content_right - content_left).ceil() as usize;
    if width < 100 {
        return Vec::new();
    }
    let mut occ = vec![0u32; width + 1];
    for r in runs {
        let a = ((r.x - content_left).floor().max(0.0) as usize).min(width);
        let b = ((r.x + r.width - content_left).ceil().max(0.0) as usize).min(width);
        for slot in &mut occ[a..=b] {
            *slot += 1;
        }
    }

    let margin_lo = (width as f64 * 0.20) as usize;
    let margin_hi = (width as f64 * 0.80) as usize;
    let min_gutter_pts = 10usize;

    let mut gutters: Vec<(f64, f64)> = Vec::new();
    let mut i = margin_lo;
    while i < margin_hi {
        if occ[i] == 0 {
            let start = i;
            while i < margin_hi && occ[i] == 0 {
                i += 1;
            }
            let len = i - start;
            if len >= min_gutter_pts {
                // Ensure both sides have real text mass
                let left_mass: u32 = occ[..start].iter().sum();
                let right_mass: u32 = occ[i..].iter().sum();
                if left_mass >= 40 && right_mass >= 40 {
                    gutters.push((content_left + start as f64, content_left + i as f64));
                }
            }
        } else {
            i += 1;
        }
    }

    // Keep up to 2 widest gutters (supports up to 3 columns cleanly)
    if gutters.len() > 2 {
        gutters.sort_by(|a, b| (b.1 - b.0).total_cmp(&(a.1 - a.0)));
        gutters.truncate(2);
        gutters.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    gutters
}

// ============================================================================
// Multi-Page Running Header & Footer Detection
// ============================================================================

/// Detected running header/footer strings and per-page excluded run indices.
#[derive(Debug, Clone, Default)]
pub struct RunningBands {
    pub header_text: Option<String>,
    pub footer_text: Option<String>,
    /// Per-page set of `text_runs` indices belonging to running headers/footers.
    pub excluded_runs: Vec<HashSet<usize>>,
}

/// Detect repeated running headers (top 10%) and footers (bottom 10%) across multi-page PDFs.
pub fn detect_running_headers_footers(pages: &[PdfPageContent]) -> RunningBands {
    let mut out = RunningBands {
        header_text: None,
        footer_text: None,
        excluded_runs: vec![HashSet::new(); pages.len()],
    };
    if pages.len() < 2 {
        return out;
    }

    type BandCountMap = HashMap<String, (usize, String, Vec<(usize, Vec<usize>)>)>;
    let mut top_counts: BandCountMap = HashMap::new();
    let mut bot_counts: BandCountMap = HashMap::new();

    for (p_idx, page) in pages.iter().enumerate() {
        let top_lim = page.page_height_pt * 0.10;
        let bot_lim = page.page_height_pt * 0.90;

        let mut top_idx_runs: Vec<(usize, PdfTextRun)> = Vec::new();
        let mut bot_idx_runs: Vec<(usize, PdfTextRun)> = Vec::new();

        for (r_idx, run) in page.text_runs.iter().enumerate() {
            if run.text.trim().is_empty() {
                continue;
            }
            if run.y_top <= top_lim {
                top_idx_runs.push((r_idx, run.clone()));
            } else if run.y_top >= bot_lim {
                bot_idx_runs.push((r_idx, run.clone()));
            }
        }

        if !top_idx_runs.is_empty() {
            let text = top_idx_runs
                .iter()
                .map(|(_, r)| r.text.trim())
                .collect::<Vec<_>>()
                .join(" ");
            let norm = normalize_running_band(&text);
            if !norm.is_empty() && norm.len() <= 120 {
                let ids: Vec<usize> = top_idx_runs.iter().map(|(i, _)| *i).collect();
                let entry = top_counts
                    .entry(norm)
                    .or_insert_with(|| (0, text.clone(), Vec::new()));
                entry.0 += 1;
                entry.2.push((p_idx, ids));
            }
        }

        if !bot_idx_runs.is_empty() {
            let text = bot_idx_runs
                .iter()
                .map(|(_, r)| r.text.trim())
                .collect::<Vec<_>>()
                .join(" ");
            let norm = normalize_running_band(&text);
            if !norm.is_empty() && norm.len() <= 120 {
                let ids: Vec<usize> = bot_idx_runs.iter().map(|(i, _)| *i).collect();
                let entry = bot_counts
                    .entry(norm)
                    .or_insert_with(|| (0, text.clone(), Vec::new()));
                entry.0 += 1;
                entry.2.push((p_idx, ids));
            }
        }
    }

    let min_pages = (pages.len().div_ceil(2)).max(2);

    if let Some((_, (_, sample, locs))) = top_counts
        .into_iter()
        .filter(|(_, (cnt, _, _))| *cnt >= min_pages)
        .max_by_key(|(_, (cnt, _, _))| *cnt)
    {
        out.header_text = Some(sample);
        for (p_idx, r_idxs) in locs {
            for r_idx in r_idxs {
                out.excluded_runs[p_idx].insert(r_idx);
            }
        }
    }

    if let Some((_, (_, sample, locs))) = bot_counts
        .into_iter()
        .filter(|(_, (cnt, _, _))| *cnt >= min_pages)
        .max_by_key(|(_, (cnt, _, _))| *cnt)
    {
        out.footer_text = Some(sample);
        for (p_idx, r_idxs) in locs {
            for r_idx in r_idxs {
                out.excluded_runs[p_idx].insert(r_idx);
            }
        }
    }

    out
}

fn normalize_running_band(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_digit = false;
    for ch in s.trim().chars() {
        if ch.is_ascii_digit() {
            if !prev_digit {
                out.push('#');
                prev_digit = true;
            }
        } else {
            prev_digit = false;
            out.push(ch);
        }
    }
    out
}
