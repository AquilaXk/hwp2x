//! Multi-Format Table Linearizer for Complex Merged Korean Tables.
//!
//! Resolves `row_span` / `col_span` grids into a canonical cell matrix, collapses
//! multi-row header hierarchies into unambiguous column paths (e.g.
//! `"2025년 > 상반기"`), propagates vertically/horizontally merged data labels into
//! self-contained row facts, and renders tables in 6 LLM/RAG-ready formats:
//! - [`LinearizeFormat::Otsl`]
//! - [`LinearizeFormat::Markdown`]
//! - [`LinearizeFormat::Html`]
//! - [`LinearizeFormat::JsonRecords`]
//! - [`LinearizeFormat::KeyValueTriples`]
//! - [`LinearizeFormat::NaturalKorean`]
//!
//! 100% WASM-safe and deterministic.

use crate::model::{Paragraph, Table, TableCell, TableRow};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Supported LLM / RAG table serialization formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinearizeFormat {
    /// IBM/Docling-style OTSL markup (`<otsl><fcel>...<ecel><lcel><ucel><xcel><nl></otsl>`).
    Otsl,
    /// GitHub-Flavored Markdown pipe table with flattened hierarchical headers.
    #[default]
    Markdown,
    /// Semantic HTML `<table>` preserving `colspan`/`rowspan` and `<thead>`/`<tbody>`.
    Html,
    /// JSON array of row objects keyed by hierarchical column header paths.
    JsonRecords,
    /// Self-contained `(subject, header_path, value)` key-value triples, one per fact.
    KeyValueTriples,
    /// Natural Korean prose sentences per row with Hangul particle agreement (`은/는`, `이/가`).
    NaturalKorean,
}

/// Options controlling header resolution and formatting in [`linearize_table_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearizeOptions {
    /// Separator joining stacked multi-row header cells (default `" > "`).
    pub header_path_separator: String,
    /// If no cell has `is_header == true`, treat row 0 as the header row when `rows >= 2`.
    pub infer_first_row_header: bool,
    /// Pretty-print JSON for [`LinearizeFormat::JsonRecords`] (default `false`, compact deterministic JSON).
    pub pretty_json: bool,
}

impl Default for LinearizeOptions {
    fn default() -> Self {
        Self {
            header_path_separator: " > ".to_string(),
            infer_first_row_header: true,
            pretty_json: false,
        }
    }
}

/// A single structured `(subject, predicate, object)` fact extracted from a table row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableTriple {
    /// 0-based body row index (excluding header rows).
    pub row_index: usize,
    /// Row entity / subject label (derived from leading key column(s) or `행 N`).
    pub subject: String,
    /// Hierarchical column header path (e.g. `"2025년 > 상반기"`).
    pub predicate: String,
    /// Resolved cell text value.
    pub object: String,
}

#[derive(Debug, Clone)]
enum GridSlot {
    Empty,
    Origin {
        row_span: usize,
        col_span: usize,
        is_header: bool,
        text: String,
    },
    Spanned {
        origin_row: usize,
        origin_col: usize,
        from_left: bool,
        from_up: bool,
    },
}

/// Canonical resolved 2D grid for a [`Table`] with merged spans expanded and header hierarchy detected.
#[derive(Debug, Clone)]
pub struct ResolvedTableGrid {
    pub num_rows: usize,
    pub num_cols: usize,
    pub header_row_count: usize,
    pub col_headers: Vec<String>,
    grid: Vec<Vec<GridSlot>>,
}

impl ResolvedTableGrid {
    /// Resolves `table` into a canonical grid with hierarchical column headers.
    pub fn from_table(table: &Table, opts: &LinearizeOptions) -> Self {
        let mut num_rows = table.rows.len();
        let mut num_cols = usize::from(table.col_count.max(1));

        // First scan to determine true grid extents including any spans extending beyond declared dims.
        for (r_idx, row) in table.rows.iter().enumerate() {
            let mut fallback_col = 0usize;
            for cell in &row.cells {
                let c0 = usize::from(cell.col).max(fallback_col);
                let rs = usize::from(cell.row_span.max(1));
                let cs = usize::from(cell.col_span.max(1));
                num_rows = num_rows.max(r_idx + rs);
                num_cols = num_cols.max(c0 + cs);
                fallback_col = c0 + cs;
            }
        }

        if num_rows == 0 {
            return Self {
                num_rows: 0,
                num_cols: 0,
                header_row_count: 0,
                col_headers: Vec::new(),
                grid: Vec::new(),
            };
        }

        let mut grid = vec![vec![GridSlot::Empty; num_cols]; num_rows];

        for (r_idx, row) in table.rows.iter().enumerate() {
            for cell in &row.cells {
                let mut c0 = usize::from(cell.col);
                // If `cell.col` collides with an upper row_span or earlier cell, scan right to next free slot.
                if c0 < num_cols && !matches!(grid[r_idx][c0], GridSlot::Empty) {
                    if let Some(free_c) =
                        (c0..num_cols).find(|&c| matches!(grid[r_idx][c], GridSlot::Empty))
                    {
                        c0 = free_c;
                    } else {
                        continue;
                    }
                }
                if c0 >= num_cols {
                    continue;
                }

                let rs = usize::from(cell.row_span.max(1)).min(num_rows - r_idx);
                let cs = usize::from(cell.col_span.max(1)).min(num_cols - c0);
                let text = normalize_cell_text(&cell.plain_text());

                grid[r_idx][c0] = GridSlot::Origin {
                    row_span: rs,
                    col_span: cs,
                    is_header: cell.is_header,
                    text,
                };

                for dr in 0..rs {
                    for dc in 0..cs {
                        if dr == 0 && dc == 0 {
                            continue;
                        }
                        grid[r_idx + dr][c0 + dc] = GridSlot::Spanned {
                            origin_row: r_idx,
                            origin_col: c0,
                            from_left: dc > 0,
                            from_up: dr > 0,
                        };
                    }
                }
            }
        }

        let header_row_count = detect_header_row_count(&grid, num_rows, opts);
        let col_headers = build_col_headers(
            &grid,
            num_cols,
            header_row_count,
            &opts.header_path_separator,
        );

        Self {
            num_rows,
            num_cols,
            header_row_count,
            col_headers,
            grid,
        }
    }

    /// Returns the resolved text value at `(row, col)`, following merged spans back to their origin.
    pub fn cell_text(&self, row: usize, col: usize) -> &str {
        match self.grid.get(row).and_then(|r| r.get(col)) {
            Some(GridSlot::Origin { text, .. }) => text.as_str(),
            Some(GridSlot::Spanned {
                origin_row,
                origin_col,
                ..
            }) => match self.grid.get(*origin_row).and_then(|r| r.get(*origin_col)) {
                Some(GridSlot::Origin { text, .. }) => text.as_str(),
                _ => "",
            },
            _ => "",
        }
    }

    /// Number of non-header body rows in the table.
    pub fn body_row_count(&self) -> usize {
        self.num_rows.saturating_sub(self.header_row_count)
    }

    /// Returns expanded values for body row `body_idx` (`0..body_row_count()`).
    pub fn body_row_values(&self, body_idx: usize) -> Vec<String> {
        let r = self.header_row_count + body_idx;
        if r >= self.num_rows {
            return Vec::new();
        }
        (0..self.num_cols)
            .map(|c| self.cell_text(r, c).to_string())
            .collect()
    }

    /// Builds a self-contained sub-[`Table`] containing the flattened header row (if any)
    /// plus the expanded body rows in `body_range`. Used by the RAG chunker when splitting
    /// mega-tables while repeating headers in every chunk.
    pub fn slice_subtable(&self, source: &Table, body_start: usize, body_end: usize) -> Table {
        let clamped_start = body_start.min(self.body_row_count());
        let clamped_end = body_end.min(self.body_row_count());
        let cols = self.num_cols.max(1);

        let mut rows: Vec<TableRow> = Vec::new();
        let col_w = crate::units::HwpUnit::new(source.width.raw() / (cols as i32));

        // Repeat header rows: if original header rows are clean and fit, preserve the full
        // multi-row header hierarchy!
        if self.header_row_count > 0 {
            for r in 0..self.header_row_count {
                let mut cells = Vec::new();
                for c in 0..self.num_cols {
                    if let GridSlot::Origin {
                        row_span,
                        col_span,
                        text,
                        ..
                    } = &self.grid[r][c]
                    {
                        let mut cell = TableCell::simple(c as u16, r as u16, col_w, text.clone());
                        cell.row_span = (*row_span).min(self.header_row_count - r) as u16;
                        cell.col_span = *col_span as u16;
                        cell.is_header = true;
                        cell.border_fill_id = 2;
                        cells.push(cell);
                    }
                }
                rows.push(TableRow { cells });
            }
        }

        // Append expanded body rows so every split chunk carries full merged-cell context.
        for b_idx in clamped_start..clamped_end {
            let r_out = rows.len() as u16;
            let mut cells = Vec::with_capacity(self.num_cols);
            for c in 0..self.num_cols {
                let val = self.cell_text(self.header_row_count + b_idx, c);
                let mut cell = TableCell::simple(c as u16, r_out, col_w, val.to_string());
                cell.is_header = false;
                cell.border_fill_id = 1;
                cell.paragraphs = vec![Paragraph::from_text(val)];
                cells.push(cell);
            }
            rows.push(TableRow { cells });
        }

        Table {
            id: source.id,
            row_count: rows.len() as u16,
            col_count: self.num_cols as u16,
            width: source.width,
            height: source.height,
            cell_spacing: source.cell_spacing,
            page_break: source.page_break,
            repeat_header: true,
            treat_as_char: source.treat_as_char,
            wrap_mode: source.wrap_mode,
            outer_margin: source.outer_margin,
            border_fill_id: source.border_fill_id,
            rows,
        }
    }
}

/// Linearizes `table` into `format` using default [`LinearizeOptions`].
pub fn linearize_table(table: &Table, format: LinearizeFormat) -> String {
    linearize_table_with_options(table, format, &LinearizeOptions::default())
}

/// Linearizes `table` into `format` using custom [`LinearizeOptions`].
pub fn linearize_table_with_options(
    table: &Table,
    format: LinearizeFormat,
    opts: &LinearizeOptions,
) -> String {
    let resolved = ResolvedTableGrid::from_table(table, opts);
    linearize_resolved(&resolved, format, opts)
}

/// Linearizes an already-resolved [`ResolvedTableGrid`].
pub fn linearize_resolved(
    resolved: &ResolvedTableGrid,
    format: LinearizeFormat,
    opts: &LinearizeOptions,
) -> String {
    match format {
        LinearizeFormat::Otsl => render_otsl(resolved),
        LinearizeFormat::Markdown => render_markdown(resolved),
        LinearizeFormat::Html => render_html(resolved),
        LinearizeFormat::JsonRecords => render_json_records(resolved, opts.pretty_json),
        LinearizeFormat::KeyValueTriples => render_kv_triples(resolved),
        LinearizeFormat::NaturalKorean => render_natural_korean(resolved),
    }
}

/// Extracts structured `(subject, predicate, object)` triples from `table`.
pub fn extract_table_triples(table: &Table) -> Vec<TableTriple> {
    let opts = LinearizeOptions::default();
    let resolved = ResolvedTableGrid::from_table(table, &opts);
    extract_triples_from_resolved(&resolved)
}

fn detect_header_row_count(
    grid: &[Vec<GridSlot>],
    num_rows: usize,
    opts: &LinearizeOptions,
) -> usize {
    if num_rows == 0 {
        return 0;
    }

    // Collect contiguous leading rows flagged as header, extending through any header cell's row_span.
    let mut header_end = 0usize;
    for (r, row) in grid.iter().enumerate().take(num_rows) {
        let mut row_has_header_origin = false;
        let mut max_span_end = header_end;
        for slot in row {
            if let GridSlot::Origin {
                row_span,
                is_header: true,
                ..
            } = slot
            {
                row_has_header_origin = true;
                max_span_end = max_span_end.max(r + *row_span);
            }
        }
        if row_has_header_origin {
            header_end = header_end.max(r + 1).max(max_span_end);
        } else if r >= header_end {
            break;
        }
    }

    if header_end == 0 && opts.infer_first_row_header && num_rows >= 2 {
        // Infer header depth from row 0's maximum row_span (capped strictly below num_rows).
        let mut inferred = 1usize;
        for slot in &grid[0] {
            if let GridSlot::Origin { row_span, .. } = slot {
                inferred = inferred.max(*row_span);
            }
        }
        header_end = inferred.min(num_rows - 1);
    }

    header_end.min(num_rows)
}

fn build_col_headers(
    grid: &[Vec<GridSlot>],
    num_cols: usize,
    header_row_count: usize,
    sep: &str,
) -> Vec<String> {
    let mut headers = Vec::with_capacity(num_cols);
    for c in 0..num_cols {
        let mut parts: Vec<String> = Vec::new();
        for r in 0..header_row_count {
            let txt = match &grid[r][c] {
                GridSlot::Origin { text, .. } => text.as_str(),
                GridSlot::Spanned {
                    origin_row,
                    origin_col,
                    ..
                } => match &grid[*origin_row][*origin_col] {
                    GridSlot::Origin { text, .. } => text.as_str(),
                    _ => "",
                },
                GridSlot::Empty => "",
            };
            if !txt.is_empty() && parts.last().map(String::as_str) != Some(txt) {
                parts.push(txt.to_string());
            }
        }
        if parts.is_empty() {
            headers.push(format!("열{}", c + 1));
        } else {
            headers.push(parts.join(sep));
        }
    }
    headers
}

fn deduplicate_header_keys(headers: &[String]) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let entry = counts.entry(h.as_str()).or_insert(0);
        *entry += 1;
        if *entry == 1 {
            out.push(h.clone());
        } else {
            out.push(format!("{h}_{}", *entry));
        }
    }
    out
}

fn normalize_cell_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn md_escape(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn render_otsl(resolved: &ResolvedTableGrid) -> String {
    let mut out = String::from("<otsl>");
    for row in &resolved.grid {
        for slot in row {
            match slot {
                GridSlot::Origin { text, .. } => {
                    if text.is_empty() {
                        out.push_str("<ecel>");
                    } else {
                        out.push_str("<fcel>");
                        out.push_str(&xml_escape(text));
                    }
                }
                GridSlot::Empty => out.push_str("<ecel>"),
                GridSlot::Spanned {
                    from_left, from_up, ..
                } => match (*from_up, *from_left) {
                    (false, true) => out.push_str("<lcel>"),
                    (true, false) => out.push_str("<ucel>"),
                    (true, true) => out.push_str("<xcel>"),
                    (false, false) => out.push_str("<ecel>"),
                },
            }
        }
        out.push_str("<nl>");
    }
    out.push_str("</otsl>");
    out
}

fn render_markdown(resolved: &ResolvedTableGrid) -> String {
    if resolved.num_rows == 0 || resolved.num_cols == 0 {
        return String::new();
    }

    let mut lines: Vec<String> = Vec::new();
    // Header row uses resolved hierarchical column paths.
    let header_line = format!(
        "| {} |",
        resolved
            .col_headers
            .iter()
            .map(|h| md_escape(h))
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let sep_line = format!("| {} |", vec!["---"; resolved.num_cols].join(" | "));
    lines.push(header_line);
    lines.push(sep_line);

    for b_idx in 0..resolved.body_row_count() {
        let vals = resolved.body_row_values(b_idx);
        lines.push(format!(
            "| {} |",
            vals.iter()
                .map(|v| md_escape(v))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }

    lines.join("\n")
}

fn render_html(resolved: &ResolvedTableGrid) -> String {
    if resolved.num_rows == 0 || resolved.num_cols == 0 {
        return "<table></table>".to_string();
    }

    let mut out = String::from("<table>\n");
    if resolved.header_row_count > 0 {
        out.push_str("  <thead>\n");
        for row in resolved.grid.iter().take(resolved.header_row_count) {
            render_html_row(&mut out, row, "th");
        }
        out.push_str("  </thead>\n");
    }

    if resolved.body_row_count() > 0 {
        out.push_str("  <tbody>\n");
        for row in resolved
            .grid
            .iter()
            .take(resolved.num_rows)
            .skip(resolved.header_row_count)
        {
            render_html_row(&mut out, row, "td");
        }
        out.push_str("  </tbody>\n");
    }

    out.push_str("</table>");
    out
}

fn render_html_row(out: &mut String, row: &[GridSlot], tag: &str) {
    out.push_str("    <tr>");
    for slot in row {
        match slot {
            GridSlot::Origin {
                row_span,
                col_span,
                text,
                ..
            } => {
                out.push('<');
                out.push_str(tag);
                if *col_span > 1 {
                    out.push_str(&format!(" colspan=\"{col_span}\""));
                }
                if *row_span > 1 {
                    out.push_str(&format!(" rowspan=\"{row_span}\""));
                }
                out.push('>');
                out.push_str(&xml_escape(text));
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
            GridSlot::Empty => {
                out.push('<');
                out.push_str(tag);
                out.push_str("></");
                out.push_str(tag);
                out.push('>');
            }
            GridSlot::Spanned { .. } => {
                // Omitted in HTML because the origin cell carries colspan/rowspan.
            }
        }
    }
    out.push_str("</tr>\n");
}

fn render_json_records(resolved: &ResolvedTableGrid, pretty: bool) -> String {
    let keys = deduplicate_header_keys(&resolved.col_headers);
    let mut records: Vec<serde_json::Value> = Vec::with_capacity(resolved.body_row_count());

    for b_idx in 0..resolved.body_row_count() {
        let vals = resolved.body_row_values(b_idx);
        let mut obj = serde_json::Map::new();
        for (k, v) in keys.iter().zip(vals) {
            obj.insert(k.clone(), serde_json::Value::String(v));
        }
        records.push(serde_json::Value::Object(obj));
    }

    if pretty {
        serde_json::to_string_pretty(&records).unwrap_or_else(|_| "[]".to_string())
    } else {
        serde_json::to_string(&records).unwrap_or_else(|_| "[]".to_string())
    }
}

fn extract_triples_from_resolved(resolved: &ResolvedTableGrid) -> Vec<TableTriple> {
    let mut triples = Vec::new();
    if resolved.num_cols == 0 {
        return triples;
    }

    // Identify leading row-group key columns (e.g. col 0, plus col 1 if col 0 has vertical row_span in body).
    let key_col_count = detect_row_key_columns(resolved);

    for b_idx in 0..resolved.body_row_count() {
        let vals = resolved.body_row_values(b_idx);
        let subject_parts: Vec<&str> = vals
            .iter()
            .take(key_col_count)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
            .collect();
        let subject = if subject_parts.is_empty() {
            format!("행{}", b_idx + 1)
        } else {
            subject_parts.join(" / ")
        };

        let start_col = if resolved.num_cols > key_col_count {
            key_col_count
        } else {
            0
        };

        for c in start_col..resolved.num_cols {
            let val = vals.get(c).map(String::as_str).unwrap_or("");
            if val.is_empty() {
                continue;
            }
            let pred = resolved
                .col_headers
                .get(c)
                .cloned()
                .unwrap_or_else(|| format!("열{}", c + 1));
            triples.push(TableTriple {
                row_index: b_idx,
                subject: subject.clone(),
                predicate: pred,
                object: val.to_string(),
            });
        }
    }

    triples
}

fn detect_row_key_columns(resolved: &ResolvedTableGrid) -> usize {
    if resolved.num_cols <= 1 {
        return 1;
    }
    // Check whether column 0 has vertically merged body cells (group label + sub-category in col 1).
    let col0_has_body_rowspan = (resolved.header_row_count..resolved.num_rows).any(|r| {
        matches!(
            resolved.grid[r][0],
            GridSlot::Origin { row_span, .. } if row_span > 1
        )
    });
    if col0_has_body_rowspan && resolved.num_cols >= 3 {
        2
    } else {
        1
    }
}

fn render_kv_triples(resolved: &ResolvedTableGrid) -> String {
    let triples = extract_triples_from_resolved(resolved);
    triples
        .into_iter()
        .map(|t| format!("({}, {}, {})", t.subject, t.predicate, t.object))
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_natural_korean(resolved: &ResolvedTableGrid) -> String {
    if resolved.num_rows == 0 || resolved.num_cols == 0 {
        return String::new();
    }

    let key_cols = detect_row_key_columns(resolved);
    let mut sentences: Vec<String> = Vec::with_capacity(resolved.body_row_count());

    for b_idx in 0..resolved.body_row_count() {
        let vals = resolved.body_row_values(b_idx);
        if vals.iter().all(|v| v.is_empty()) {
            continue;
        }

        // Build leading subject clause from key column(s).
        let mut lead_clauses: Vec<String> = Vec::new();
        for (c, h) in resolved
            .col_headers
            .iter()
            .enumerate()
            .take(key_cols.min(resolved.num_cols))
        {
            let v = vals.get(c).map(String::as_str).unwrap_or("");
            if !v.is_empty() {
                let p = topic_particle(h);
                lead_clauses.push(format!("{h}{p} {v}"));
            }
        }

        // Build remaining attribute clauses.
        let mut attr_clauses: Vec<String> = Vec::new();
        for (c, h) in resolved
            .col_headers
            .iter()
            .enumerate()
            .take(resolved.num_cols)
            .skip(key_cols)
        {
            let v = vals.get(c).map(String::as_str).unwrap_or("");
            if !v.is_empty() {
                let p = topic_particle(h);
                attr_clauses.push(format!("{h}{p} {v}"));
            }
        }

        let sentence = match (lead_clauses.is_empty(), attr_clauses.is_empty()) {
            (false, false) => format!(
                "{}이며, {}입니다.",
                lead_clauses.join(", "),
                attr_clauses.join(", ")
            ),
            (false, true) => format!("{}입니다.", lead_clauses.join(", ")),
            (true, false) => format!("{}입니다.", attr_clauses.join(", ")),
            (true, true) => continue,
        };
        sentences.push(sentence);
    }

    sentences.join("\n")
}

/// Selects Korean topic particle (`은` vs `는`) based on the final Hangul syllable's batchim (jongseong).
fn topic_particle(word: &str) -> &'static str {
    let last_korean = word
        .chars()
        .rev()
        .find(|&ch| (0xAC00..=0xD7A3).contains(&(ch as u32)));
    if let Some(ch) = last_korean {
        let jongseong = ((ch as u32) - 0xAC00) % 28;
        if jongseong != 0 {
            return "은";
        }
        return "는";
    }
    // Fallback for digits/ASCII endings (e.g., 1,3,6,7,8,0 have batchim in Korean reading).
    if let Some(last) = word.chars().rev().find(|c| c.is_ascii_alphanumeric()) {
        if matches!(
            last,
            '0' | '1' | '3' | '6' | '7' | '8' | 'l' | 'm' | 'n' | 'r' | 'L' | 'M' | 'N' | 'R'
        ) {
            return "은";
        }
        return "는";
    }
    "는"
}
