//! Pivot Table Aggregation Engine (`tables_pro::pivot`).
//!
//! Aggregates any tabular dataset or HWP [`Table`] into a styled HWP [`Table`]
//! with multi-level merged column headers, optional vertically merged row group
//! headers, group subtotals, column/row/grand totals, and configurable numeric formatting.

use crate::document_core::tables_pro::{
    NumberFormatSpec, ensure_bold_char_shape, ensure_solid_border_fill, format_number,
    parse_number, resolve_cell_anchor,
};
use crate::error::{Hwp2xError, Result};
use crate::model::{
    DocInfo, Paragraph, Run, Table, TableCell, TablePageBreak, TableRow, TextWrapMode,
    VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Aggregation function applied to pivot value buckets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PivotAgg {
    Sum,
    Count,
    Avg,
    Min,
    Max,
    /// Sample standard deviation (`s = sqrt(sum((x - mean)^2) / (n - 1))`, `0.0` when `n == 1`).
    StdDev,
}

impl PivotAgg {
    /// Human-readable short label for headers.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sum => "SUM",
            Self::Count => "COUNT",
            Self::Avg => "AVG",
            Self::Min => "MIN",
            Self::Max => "MAX",
            Self::StdDev => "STDDEV",
        }
    }
}

/// Declarative pivot table specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PivotSpec {
    pub row_fields: Vec<String>,
    pub col_fields: Vec<String>,
    pub value_field: String,
    pub agg: PivotAgg,
    pub show_row_totals: bool,
    pub show_col_totals: bool,
    pub show_grand_total: bool,
}

impl PivotSpec {
    /// Convenience constructor with all totals enabled by default.
    pub fn new(
        row_fields: Vec<String>,
        col_fields: Vec<String>,
        value_field: impl Into<String>,
        agg: PivotAgg,
    ) -> Self {
        Self {
            row_fields,
            col_fields,
            value_field: value_field.into(),
            agg,
            show_row_totals: true,
            show_col_totals: true,
            show_grand_total: true,
        }
    }
}

/// Styling, formatting, and layout options for rendered pivot HWP tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PivotRenderOptions {
    pub table_id: u32,
    pub total_width: HwpUnit,
    pub row_height: HwpUnit,
    pub number_format: NumberFormatSpec,
    pub empty_value: String,
    pub row_total_label: String,
    pub grand_total_label: String,
    pub subtotal_suffix: String,
    /// Emit per-group subtotals when `row_fields.len() >= 2`.
    pub show_subtotals: bool,
    /// Vertically merge repeated outer row-field labels across contiguous group rows.
    pub merge_row_headers: bool,
    pub header_bg: ColorRef,
    pub subtotal_bg: ColorRef,
    pub total_bg: ColorRef,
}

impl Default for PivotRenderOptions {
    fn default() -> Self {
        Self {
            table_id: 1,
            total_width: HwpUnit::from_mm(160.0),
            row_height: HwpUnit::from_mm(8.0),
            number_format: NumberFormatSpec::Auto,
            empty_value: String::new(),
            row_total_label: "합계".to_string(),
            grand_total_label: "총계".to_string(),
            subtotal_suffix: "소계".to_string(),
            show_subtotals: true,
            merge_row_headers: true,
            header_bg: ColorRef::rgb(228, 236, 247),
            subtotal_bg: ColorRef::rgb(243, 246, 250),
            total_bg: ColorRef::rgb(217, 228, 242),
        }
    }
}

/// Generic in-memory tabular dataset (header names + string rows).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TabularDataset {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl TabularDataset {
    /// Create a dataset directly from headers and string rows.
    pub fn new(headers: Vec<String>, rows: Vec<Vec<String>>) -> Self {
        Self { headers, rows }
    }

    /// Extract a [`TabularDataset`] from an HWP [`Table`], treating row 0 as column headers.
    pub fn from_table(table: &Table) -> Self {
        let col_count = usize::from(table.col_count);
        if table.rows.is_empty() || col_count == 0 {
            return Self::default();
        }
        let read_row = |r: usize| -> Vec<String> {
            (0..col_count)
                .map(|c| {
                    resolve_cell_anchor(table, r, c)
                        .and_then(|(ar, ac)| table.cell(ar, ac))
                        .map(|cell| cell.plain_text().trim().to_string())
                        .unwrap_or_default()
                })
                .collect()
        };

        let headers = read_row(0);
        let rows = (1..table.rows.len()).map(read_row).collect();
        Self { headers, rows }
    }

    /// Materialize this dataset into a clean unmerged HWP [`Table`].
    pub fn to_table(&self, total_width: HwpUnit) -> Table {
        let col_count = self
            .headers
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0));
        if col_count == 0 {
            return Table::new_grid(1, 0, 1, total_width);
        }
        let row_count = 1 + self.rows.len();
        let mut table = Table::new_grid(1, row_count as u16, col_count as u16, total_width);
        for (c, h) in self.headers.iter().enumerate() {
            if let Some(cell) = table.cell_mut(0, c) {
                cell.paragraphs = vec![Paragraph::from_text(h.clone())];
                cell.is_header = true;
            }
        }
        for (r_idx, row) in self.rows.iter().enumerate() {
            for (c, val) in row.iter().enumerate() {
                if let Some(cell) = table.cell_mut(r_idx + 1, c) {
                    cell.paragraphs = vec![Paragraph::from_text(val.clone())];
                    cell.is_header = false;
                }
            }
        }
        table
    }
}

/// Complete pivot computation output pairing the rendered HWP [`Table`] with
/// exact numerical aggregates and structural metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PivotResult {
    pub table: Table,
    pub row_keys: Vec<Vec<String>>,
    pub col_keys: Vec<Vec<String>>,
    pub header_row_count: usize,
    pub data_row_count: usize,
    pub subtotal_row_indices: Vec<usize>,
    pub grand_total_row_index: Option<usize>,
    pub grand_total_value: Option<f64>,
    pub cell_values: BTreeMap<(Vec<String>, Vec<String>), f64>,
    pub row_totals: BTreeMap<Vec<String>, f64>,
    pub col_totals: BTreeMap<Vec<String>, f64>,
}

/// Raw accumulator ensuring exact re-aggregation across subtotals and grand totals.
#[derive(Debug, Clone, Default)]
struct AggBucket {
    numeric: Vec<f64>,
    non_empty_count: usize,
}

impl AggBucket {
    fn push(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            self.non_empty_count += 1;
            if let Some(v) = parse_number(trimmed) {
                self.numeric.push(v);
            }
        }
    }

    fn evaluate(&self, agg: PivotAgg) -> Option<f64> {
        match agg {
            PivotAgg::Count => {
                if self.non_empty_count > 0 {
                    Some(self.non_empty_count as f64)
                } else {
                    None
                }
            }
            PivotAgg::Sum => {
                if self.numeric.is_empty() {
                    None
                } else {
                    Some(self.numeric.iter().sum())
                }
            }
            PivotAgg::Avg => {
                if self.numeric.is_empty() {
                    None
                } else {
                    Some(self.numeric.iter().sum::<f64>() / (self.numeric.len() as f64))
                }
            }
            PivotAgg::Min => self.numeric.iter().copied().reduce(f64::min),
            PivotAgg::Max => self.numeric.iter().copied().reduce(f64::max),
            PivotAgg::StdDev => {
                let n = self.numeric.len();
                if n == 0 {
                    None
                } else if n == 1 {
                    Some(0.0)
                } else {
                    let mean = self.numeric.iter().sum::<f64>() / (n as f64);
                    let sum_sq: f64 = self.numeric.iter().map(|x| (x - mean).powi(2)).sum();
                    Some((sum_sq / ((n - 1) as f64)).sqrt())
                }
            }
        }
    }
}

/// Build a styled pivot HWP [`Table`] directly from a source HWP [`Table`] using default options.
pub fn build_pivot_table(source: &Table, spec: &PivotSpec) -> Result<Table> {
    let opts = PivotRenderOptions {
        total_width: if source.width.raw() > 0 {
            source.width
        } else {
            HwpUnit::from_mm(160.0)
        },
        ..PivotRenderOptions::default()
    };
    let result = build_pivot_table_with_options(source, spec, &opts, None)?;
    Ok(result.table)
}

/// Build a [`PivotResult`] from a source HWP [`Table`] with full options and optional [`DocInfo`] style registration.
pub fn build_pivot_table_with_options(
    source: &Table,
    spec: &PivotSpec,
    opts: &PivotRenderOptions,
    doc_info: Option<&mut DocInfo>,
) -> Result<PivotResult> {
    let dataset = TabularDataset::from_table(source);
    build_pivot_from_dataset(&dataset, spec, opts, doc_info)
}

/// Build a [`PivotResult`] from a [`TabularDataset`].
pub fn build_pivot_from_dataset(
    dataset: &TabularDataset,
    spec: &PivotSpec,
    opts: &PivotRenderOptions,
    doc_info: Option<&mut DocInfo>,
) -> Result<PivotResult> {
    if dataset.headers.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Pivot source dataset has no header row".to_string(),
        ));
    }

    let find_col = |name: &str| -> Result<usize> {
        dataset
            .headers
            .iter()
            .position(|h| h.trim() == name.trim())
            .ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!("Pivot field '{name}' not found in headers"))
            })
    };

    let row_indices: Vec<usize> = spec
        .row_fields
        .iter()
        .map(|f| find_col(f))
        .collect::<Result<Vec<_>>>()?;
    let col_indices: Vec<usize> = spec
        .col_fields
        .iter()
        .map(|f| find_col(f))
        .collect::<Result<Vec<_>>>()?;
    let val_idx = find_col(&spec.value_field)?;

    // Resolve style IDs
    let (body_bf, header_bf, subtotal_bf, total_bf, bold_cs) = if let Some(di) = doc_info {
        let body = ensure_solid_border_fill(di, None);
        let hdr = ensure_solid_border_fill(di, Some(opts.header_bg));
        let sub = ensure_solid_border_fill(di, Some(opts.subtotal_bg));
        let tot = ensure_solid_border_fill(di, Some(opts.total_bg));
        let bold = ensure_bold_char_shape(di);
        (body, hdr, sub, tot, bold)
    } else {
        (1u16, 2u16, 2u16, 2u16, 0u16)
    };

    // Collect distinct keys and accumulate raw buckets
    let mut row_key_set: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut col_key_set: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut cell_buckets: BTreeMap<(Vec<String>, Vec<String>), AggBucket> = BTreeMap::new();
    let mut row_total_buckets: BTreeMap<Vec<String>, AggBucket> = BTreeMap::new();
    let mut col_total_buckets: BTreeMap<Vec<String>, AggBucket> = BTreeMap::new();
    let mut group_cell_buckets: BTreeMap<(String, Vec<String>), AggBucket> = BTreeMap::new();
    let mut group_total_buckets: BTreeMap<String, AggBucket> = BTreeMap::new();
    let mut grand_bucket = AggBucket::default();

    for record in &dataset.rows {
        let get = |idx: usize| -> String {
            record
                .get(idx)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        let r_key: Vec<String> = row_indices.iter().map(|&i| get(i)).collect();
        let c_key: Vec<String> = col_indices.iter().map(|&i| get(i)).collect();
        let val_str = get(val_idx);

        row_key_set.insert(r_key.clone());
        col_key_set.insert(c_key.clone());

        cell_buckets
            .entry((r_key.clone(), c_key.clone()))
            .or_default()
            .push(&val_str);
        row_total_buckets
            .entry(r_key.clone())
            .or_default()
            .push(&val_str);
        col_total_buckets
            .entry(c_key.clone())
            .or_default()
            .push(&val_str);

        if let Some(first_row_val) = r_key.first() {
            group_cell_buckets
                .entry((first_row_val.clone(), c_key.clone()))
                .or_default()
                .push(&val_str);
            group_total_buckets
                .entry(first_row_val.clone())
                .or_default()
                .push(&val_str);
        }

        grand_bucket.push(&val_str);
    }

    let row_keys: Vec<Vec<String>> = if spec.row_fields.is_empty() {
        vec![Vec::new()]
    } else {
        row_key_set.into_iter().collect()
    };
    let has_col_fields = !spec.col_fields.is_empty();
    let col_keys: Vec<Vec<String>> = if !has_col_fields {
        vec![Vec::new()]
    } else {
        col_key_set.into_iter().collect()
    };

    // Evaluate numeric maps for programmatic inspection
    let mut cell_values: BTreeMap<(Vec<String>, Vec<String>), f64> = BTreeMap::new();
    for (k, b) in &cell_buckets {
        if let Some(v) = b.evaluate(spec.agg) {
            cell_values.insert(k.clone(), v);
        }
    }
    let mut row_totals: BTreeMap<Vec<String>, f64> = BTreeMap::new();
    for (k, b) in &row_total_buckets {
        if let Some(v) = b.evaluate(spec.agg) {
            row_totals.insert(k.clone(), v);
        }
    }
    let mut col_totals: BTreeMap<Vec<String>, f64> = BTreeMap::new();
    for (k, b) in &col_total_buckets {
        if let Some(v) = b.evaluate(spec.agg) {
            col_totals.insert(k.clone(), v);
        }
    }
    let grand_total_value = grand_bucket.evaluate(spec.agg);

    // Dimensions
    let n_row_fields = spec.row_fields.len();
    let row_label_cols = n_row_fields.max(1);
    let n_val_cols = col_keys.len().max(1);
    let has_row_total_col = spec.show_row_totals && has_col_fields;
    let total_cols = row_label_cols + n_val_cols + usize::from(has_row_total_col);
    let header_row_count = spec.col_fields.len().max(1);

    let col_w = HwpUnit::new((opts.total_width.raw() / (total_cols as i32)).max(1));
    let row_h = opts.row_height;

    let make_cell = |col: usize,
                     row: usize,
                     col_span: usize,
                     row_span: usize,
                     text: String,
                     bf_id: u16,
                     is_header: bool,
                     bold: bool|
     -> TableCell {
        let cs = if bold { bold_cs } else { 0 };
        let para = if text.is_empty() {
            Paragraph::default()
        } else {
            Paragraph {
                runs: vec![Run::text(cs, text)],
                ..Paragraph::default()
            }
        };
        TableCell {
            col: col as u16,
            row: row as u16,
            col_span: col_span as u16,
            row_span: row_span as u16,
            width: HwpUnit::new(col_w.raw() * (col_span as i32)),
            height: HwpUnit::new(row_h.raw() * (row_span as i32)),
            border_fill_id: bf_id,
            margin: Margins {
                left: HwpUnit::from_mm(1.8),
                right: HwpUnit::from_mm(1.8),
                top: HwpUnit::from_mm(1.0),
                bottom: HwpUnit::from_mm(1.0),
            },
            vertical_align: VerticalAlign::Center,
            is_header,
            formula: None,
            paragraphs: vec![para],
        }
    };

    let format_val = |v: Option<f64>| -> String {
        match v {
            Some(num) => {
                if spec.agg == PivotAgg::Count
                    && matches!(opts.number_format, NumberFormatSpec::Auto)
                {
                    format_number(num, &NumberFormatSpec::Auto)
                } else {
                    format_number(num, &opts.number_format)
                }
            }
            None => opts.empty_value.clone(),
        }
    };

    let mut table_rows: Vec<TableRow> = Vec::new();

    // 1. Header rows (with horizontal col_span merging for multi-level col_fields,
    //    and vertical row_span merging for row_field titles & row total title)
    for h in 0..header_row_count {
        let mut cells = Vec::new();

        if h == 0 {
            for c in 0..row_label_cols {
                let label = spec.row_fields.get(c).cloned().unwrap_or_default();
                cells.push(make_cell(
                    c,
                    h,
                    1,
                    header_row_count,
                    label,
                    header_bf,
                    true,
                    true,
                ));
            }
        }

        if !has_col_fields || col_keys.is_empty() {
            let label = format!("{}({})", spec.agg.label(), spec.value_field);
            cells.push(make_cell(
                row_label_cols,
                h,
                1,
                1,
                label,
                header_bf,
                true,
                true,
            ));
        } else {
            let mut idx = 0;
            while idx < col_keys.len() {
                let prefix = &col_keys[idx][..=h];
                let mut run_len = 1;
                while idx + run_len < col_keys.len() && col_keys[idx + run_len][..=h] == *prefix {
                    run_len += 1;
                }
                let text = col_keys[idx][h].clone();
                cells.push(make_cell(
                    row_label_cols + idx,
                    h,
                    run_len,
                    1,
                    text,
                    header_bf,
                    true,
                    true,
                ));
                idx += run_len;
            }
        }

        if h == 0 && has_row_total_col {
            cells.push(make_cell(
                row_label_cols + n_val_cols,
                h,
                1,
                header_row_count,
                opts.row_total_label.clone(),
                header_bf,
                true,
                true,
            ));
        }

        table_rows.push(TableRow { cells });
    }

    // 2. Data rows + optional multi-level row group merging & subtotals
    let mut subtotal_row_indices = Vec::new();
    let mut data_row_count = 0usize;
    let use_groups = n_row_fields >= 2 && (opts.show_subtotals || opts.merge_row_headers);

    if use_groups {
        let mut g_start = 0;
        while g_start < row_keys.len() {
            let group_val = row_keys[g_start][0].clone();
            let mut g_end = g_start + 1;
            while g_end < row_keys.len() && row_keys[g_end][0] == group_val {
                g_end += 1;
            }
            let group_len = g_end - g_start;

            for (offset, rk) in row_keys[g_start..g_end].iter().enumerate() {
                let cur_row = table_rows.len();
                let mut cells = Vec::new();

                if opts.merge_row_headers {
                    if offset == 0 {
                        cells.push(make_cell(
                            0,
                            cur_row,
                            1,
                            group_len,
                            rk[0].clone(),
                            body_bf,
                            false,
                            false,
                        ));
                    }
                    for (c, part) in rk.iter().enumerate().skip(1) {
                        cells.push(make_cell(
                            c,
                            cur_row,
                            1,
                            1,
                            part.clone(),
                            body_bf,
                            false,
                            false,
                        ));
                    }
                } else {
                    for (c, part) in rk.iter().enumerate() {
                        cells.push(make_cell(
                            c,
                            cur_row,
                            1,
                            1,
                            part.clone(),
                            body_bf,
                            false,
                            false,
                        ));
                    }
                }

                for (j, ck) in col_keys.iter().enumerate() {
                    let v = cell_values.get(&(rk.clone(), ck.clone())).copied();
                    cells.push(make_cell(
                        row_label_cols + j,
                        cur_row,
                        1,
                        1,
                        format_val(v),
                        body_bf,
                        false,
                        false,
                    ));
                }

                if has_row_total_col {
                    let rt = row_totals.get(rk).copied();
                    cells.push(make_cell(
                        row_label_cols + n_val_cols,
                        cur_row,
                        1,
                        1,
                        format_val(rt),
                        subtotal_bf,
                        false,
                        true,
                    ));
                }

                table_rows.push(TableRow { cells });
                data_row_count += 1;
            }

            if opts.show_subtotals {
                let cur_row = table_rows.len();
                let mut cells = Vec::new();
                let label = format!("{group_val} {}", opts.subtotal_suffix);
                cells.push(make_cell(
                    0,
                    cur_row,
                    row_label_cols,
                    1,
                    label,
                    subtotal_bf,
                    false,
                    true,
                ));

                for (j, ck) in col_keys.iter().enumerate() {
                    let sub_v = group_cell_buckets
                        .get(&(group_val.clone(), ck.clone()))
                        .and_then(|b| b.evaluate(spec.agg));
                    cells.push(make_cell(
                        row_label_cols + j,
                        cur_row,
                        1,
                        1,
                        format_val(sub_v),
                        subtotal_bf,
                        false,
                        true,
                    ));
                }

                if has_row_total_col {
                    let grp_tot = group_total_buckets
                        .get(&group_val)
                        .and_then(|b| b.evaluate(spec.agg));
                    cells.push(make_cell(
                        row_label_cols + n_val_cols,
                        cur_row,
                        1,
                        1,
                        format_val(grp_tot),
                        subtotal_bf,
                        false,
                        true,
                    ));
                }

                subtotal_row_indices.push(cur_row);
                table_rows.push(TableRow { cells });
            }

            g_start = g_end;
        }
    } else {
        for rk in &row_keys {
            let cur_row = table_rows.len();
            let mut cells = Vec::new();
            if rk.is_empty() {
                cells.push(make_cell(
                    0,
                    cur_row,
                    1,
                    1,
                    format!("{}({})", spec.agg.label(), spec.value_field),
                    body_bf,
                    false,
                    true,
                ));
            } else {
                for (c, part) in rk.iter().enumerate() {
                    cells.push(make_cell(
                        c,
                        cur_row,
                        1,
                        1,
                        part.clone(),
                        body_bf,
                        false,
                        false,
                    ));
                }
            }

            for (j, ck) in col_keys.iter().enumerate() {
                let v = cell_values.get(&(rk.clone(), ck.clone())).copied();
                cells.push(make_cell(
                    row_label_cols + j,
                    cur_row,
                    1,
                    1,
                    format_val(v),
                    body_bf,
                    false,
                    false,
                ));
            }

            if has_row_total_col {
                let rt = row_totals.get(rk).copied();
                cells.push(make_cell(
                    row_label_cols + n_val_cols,
                    cur_row,
                    1,
                    1,
                    format_val(rt),
                    subtotal_bf,
                    false,
                    true,
                ));
            }

            table_rows.push(TableRow { cells });
            data_row_count += 1;
        }
    }

    // 3. Column totals & Grand Total row
    let mut grand_total_row_index = None;
    let should_emit_bottom_total =
        !spec.row_fields.is_empty() && (spec.show_col_totals || spec.show_grand_total);

    if should_emit_bottom_total {
        let cur_row = table_rows.len();
        let mut cells = Vec::new();
        cells.push(make_cell(
            0,
            cur_row,
            row_label_cols,
            1,
            opts.grand_total_label.clone(),
            total_bf,
            false,
            true,
        ));

        for (j, ck) in col_keys.iter().enumerate() {
            let text = if spec.show_col_totals || (!has_col_fields && spec.show_grand_total) {
                format_val(col_totals.get(ck).copied())
            } else {
                opts.empty_value.clone()
            };
            cells.push(make_cell(
                row_label_cols + j,
                cur_row,
                1,
                1,
                text,
                total_bf,
                false,
                true,
            ));
        }

        if has_row_total_col {
            let text = if spec.show_grand_total {
                format_val(grand_total_value)
            } else {
                opts.empty_value.clone()
            };
            cells.push(make_cell(
                row_label_cols + n_val_cols,
                cur_row,
                1,
                1,
                text,
                total_bf,
                false,
                true,
            ));
        }

        grand_total_row_index = Some(cur_row);
        table_rows.push(TableRow { cells });
    }

    let row_count = table_rows.len() as u16;
    let table = Table {
        id: opts.table_id,
        row_count,
        col_count: total_cols as u16,
        width: HwpUnit::new(col_w.raw() * (total_cols as i32)),
        height: HwpUnit::new(row_h.raw() * i32::from(row_count)),
        cell_spacing: HwpUnit::ZERO,
        page_break: TablePageBreak::Cell,
        repeat_header: true,
        treat_as_char: true,
        wrap_mode: TextWrapMode::TopAndBottom,
        outer_margin: Margins {
            left: HwpUnit::ZERO,
            right: HwpUnit::ZERO,
            top: HwpUnit::from_mm(1.5),
            bottom: HwpUnit::from_mm(1.5),
        },
        border_fill_id: body_bf,
        rows: table_rows,
    };

    Ok(PivotResult {
        table,
        row_keys,
        col_keys,
        header_row_count,
        data_row_count,
        subtotal_row_indices,
        grand_total_row_index,
        grand_total_value,
        cell_values,
        row_totals,
        col_totals,
    })
}
