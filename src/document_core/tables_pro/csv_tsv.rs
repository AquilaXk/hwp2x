//! RFC 4180 CSV / TSV / JSON-Table Bidirectional Codec (`tables_pro::csv_tsv`).
//!
//! Features:
//! - Fast streaming RFC 4180 parser ([`CsvStreamReader`]) with custom delimiters,
//!   UTF-8 BOM stripping, quoted embedded newlines/delimiters, and `""` quote escaping.
//! - Automatic column type inference (`Integer`, `Float`, `Currency`, `Percent`, `Date`, `Boolean`, `Text`).
//! - Bidirectional codecs between CSV/TSV strings, HWP [`Table`] IR, and JSON record arrays.

use crate::document_core::tables_pro::{
    parse_date_serial, parse_numeric_detailed, resolve_cell_anchor,
};
use crate::error::{Hwp2xError, Result};
use crate::model::{Paragraph, Table};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};

/// Options controlling CSV/TSV parsing and serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsvOptions {
    pub delimiter: char,
    pub has_headers: bool,
    pub strip_bom: bool,
    pub trim_unquoted_fields: bool,
    pub use_crlf: bool,
    pub write_bom: bool,
    pub quote_all: bool,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self::csv()
    }
}

impl CsvOptions {
    /// Standard RFC 4180 comma-separated values preset.
    pub const fn csv() -> Self {
        Self {
            delimiter: ',',
            has_headers: true,
            strip_bom: true,
            trim_unquoted_fields: false,
            use_crlf: false,
            write_bom: false,
            quote_all: false,
        }
    }

    /// Tab-separated values preset.
    pub const fn tsv() -> Self {
        Self {
            delimiter: '\t',
            has_headers: true,
            strip_bom: true,
            trim_unquoted_fields: false,
            use_crlf: false,
            write_bom: false,
            quote_all: false,
        }
    }

    /// Custom single-character delimiter preset (e.g. `';'` or `'|'`).
    pub const fn with_delimiter(delimiter: char) -> Self {
        Self {
            delimiter,
            ..Self::csv()
        }
    }
}

/// Automatically inferred semantic type of a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum InferredColumnType {
    #[default]
    Empty,
    Boolean,
    Integer,
    Float,
    Currency,
    Percent,
    Date,
    Text,
}

/// Parsed tabular CSV/TSV structure with inferred column types.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CsvTable {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub column_types: Vec<InferredColumnType>,
}

/// Streaming RFC 4180 CSV/TSV record reader implementing `Iterator<Item = Result<Vec<String>>>`.
pub struct CsvStreamReader<'a> {
    input: &'a str,
    pos: usize,
    delimiter: char,
    trim_unquoted: bool,
    record_index: usize,
    failed: bool,
}

impl<'a> CsvStreamReader<'a> {
    /// Create a new streaming reader over `input` using `opts`.
    pub fn new(input: &'a str, opts: &CsvOptions) -> Self {
        let trimmed_bom = if opts.strip_bom {
            input.strip_prefix('\u{FEFF}').unwrap_or(input)
        } else {
            input
        };
        Self {
            input: trimmed_bom,
            pos: 0,
            delimiter: opts.delimiter,
            trim_unquoted: opts.trim_unquoted_fields,
            record_index: 0,
            failed: false,
        }
    }

    fn peek_char(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn parse_next_record(&mut self) -> Option<Result<Vec<String>>> {
        if self.failed || self.pos >= self.input.len() {
            return None;
        }
        self.record_index += 1;
        let line_no = self.record_index;
        let mut record = Vec::new();

        loop {
            match self.peek_char() {
                Some('"') => {
                    self.next_char(); // consume opening '"'
                    let mut field = String::new();
                    let mut closed = false;

                    while let Some(ch) = self.next_char() {
                        if ch == '"' {
                            if self.peek_char() == Some('"') {
                                self.next_char(); // RFC 4180 escaped quote ""
                                field.push('"');
                            } else {
                                closed = true;
                                break;
                            }
                        } else {
                            field.push(ch);
                        }
                    }

                    if !closed {
                        self.failed = true;
                        return Some(Err(Hwp2xError::InvalidFormat(format!(
                            "CSV parse error at record {line_no}: unterminated quoted field"
                        ))));
                    }

                    record.push(field);

                    match self.peek_char() {
                        Some(ch) if ch == self.delimiter => {
                            self.next_char();
                            // If delimiter is immediately followed by EOF, push final empty field
                            if self.pos >= self.input.len() {
                                record.push(String::new());
                                return Some(Ok(record));
                            }
                        }
                        Some('\r') => {
                            self.next_char();
                            if self.peek_char() == Some('\n') {
                                self.next_char();
                            }
                            return Some(Ok(record));
                        }
                        Some('\n') => {
                            self.next_char();
                            return Some(Ok(record));
                        }
                        None => return Some(Ok(record)),
                        Some(unexpected) => {
                            self.failed = true;
                            return Some(Err(Hwp2xError::InvalidFormat(format!(
                                "CSV parse error at record {line_no}: unexpected character '{unexpected}' after closing quote"
                            ))));
                        }
                    }
                }
                _ => {
                    let start = self.pos;
                    while let Some(ch) = self.peek_char() {
                        if ch == self.delimiter || ch == '\r' || ch == '\n' {
                            break;
                        }
                        self.next_char();
                    }
                    let slice = &self.input[start..self.pos];
                    let field = if self.trim_unquoted {
                        slice.trim().to_string()
                    } else {
                        slice.to_string()
                    };
                    record.push(field);

                    match self.peek_char() {
                        Some(ch) if ch == self.delimiter => {
                            self.next_char();
                            if self.pos >= self.input.len() {
                                record.push(String::new());
                                return Some(Ok(record));
                            }
                        }
                        Some('\r') => {
                            self.next_char();
                            if self.peek_char() == Some('\n') {
                                self.next_char();
                            }
                            return Some(Ok(record));
                        }
                        Some('\n') => {
                            self.next_char();
                            return Some(Ok(record));
                        }
                        None => return Some(Ok(record)),
                        _ => {}
                    }
                }
            }
        }
    }
}

impl Iterator for CsvStreamReader<'_> {
    type Item = Result<Vec<String>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.parse_next_record()
    }
}

fn classify_cell_type(raw: &str) -> InferredColumnType {
    let s = raw.trim();
    if s.is_empty() {
        return InferredColumnType::Empty;
    }
    if s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("false") {
        return InferredColumnType::Boolean;
    }
    if parse_date_serial(s).is_some() {
        return InferredColumnType::Date;
    }
    if let Some(num) = parse_numeric_detailed(s) {
        if num.is_percent {
            return InferredColumnType::Percent;
        }
        if num.currency.is_some() {
            return InferredColumnType::Currency;
        }
        if num.is_integer {
            return InferredColumnType::Integer;
        }
        return InferredColumnType::Float;
    }
    InferredColumnType::Text
}

fn merge_column_type(acc: InferredColumnType, next: InferredColumnType) -> InferredColumnType {
    use InferredColumnType::*;
    match (acc, next) {
        (Empty, x) | (x, Empty) => x,
        (a, b) if a == b => a,
        (Integer, Float) | (Float, Integer) => Float,
        (Currency, Integer) | (Integer, Currency) | (Currency, Float) | (Float, Currency) => {
            Currency
        }
        _ => Text,
    }
}

/// Infer the tightest consistent [`InferredColumnType`] for each column across `rows`.
pub fn infer_column_types(rows: &[Vec<String>], col_count: usize) -> Vec<InferredColumnType> {
    let mut types = vec![InferredColumnType::Empty; col_count];
    for row in rows {
        for (c, ty) in types.iter_mut().enumerate() {
            if let Some(val) = row.get(c) {
                let cell_ty = classify_cell_type(val);
                *ty = merge_column_type(*ty, cell_ty);
            }
        }
    }
    types
}

/// Parse CSV/TSV text into a [`CsvTable`] with automatic column type inference.
pub fn parse_csv(input: &str, opts: &CsvOptions) -> Result<CsvTable> {
    let mut records: Vec<Vec<String>> = Vec::new();
    for rec in CsvStreamReader::new(input, opts) {
        records.push(rec?);
    }

    if records.is_empty() {
        return Ok(CsvTable::default());
    }

    let (headers, rows) = if opts.has_headers {
        let mut iter = records.into_iter();
        let hdr = iter.next().unwrap_or_default();
        let body: Vec<Vec<String>> = iter.collect();
        (hdr, body)
    } else {
        let max_cols = records.iter().map(Vec::len).max().unwrap_or(0);
        let hdr = (0..max_cols).map(|i| format!("Column{}", i + 1)).collect();
        (hdr, records)
    };

    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let column_types = infer_column_types(&rows, col_count);

    Ok(CsvTable {
        headers,
        rows,
        column_types,
    })
}

/// Parse TSV text (tab-delimited, with headers) into a [`CsvTable`].
pub fn parse_tsv(input: &str) -> Result<CsvTable> {
    parse_csv(input, &CsvOptions::tsv())
}

/// Convert parsed CSV/TSV text directly into a styled HWP [`Table`].
pub fn csv_to_hwp_table(input: &str, opts: &CsvOptions, total_width: HwpUnit) -> Result<Table> {
    let parsed = parse_csv(input, opts)?;
    let col_count = parsed
        .headers
        .len()
        .max(parsed.rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return Ok(Table::new_grid(1, 0, 1, total_width));
    }

    let header_offset = usize::from(opts.has_headers);
    let total_rows = header_offset + parsed.rows.len();
    let mut table = Table::new_grid(1, total_rows as u16, col_count as u16, total_width);

    if opts.has_headers {
        for c in 0..col_count {
            let text = parsed.headers.get(c).cloned().unwrap_or_default();
            if let Some(cell) = table.cell_mut(0, c) {
                cell.paragraphs = vec![Paragraph::from_text(text)];
                cell.is_header = true;
            }
        }
    }

    for (r_idx, row) in parsed.rows.iter().enumerate() {
        let table_r = r_idx + header_offset;
        for c in 0..col_count {
            let text = row.get(c).cloned().unwrap_or_default();
            if let Some(cell) = table.cell_mut(table_r, c) {
                cell.paragraphs = vec![Paragraph::from_text(text)];
                cell.is_header = false;
                if table_r == 0 && !opts.has_headers {
                    cell.border_fill_id = 1;
                }
            }
        }
    }

    Ok(table)
}

/// Convert TSV text directly into a styled HWP [`Table`].
pub fn tsv_to_hwp_table(input: &str, total_width: HwpUnit) -> Result<Table> {
    csv_to_hwp_table(input, &CsvOptions::tsv(), total_width)
}

/// Escape and write a single RFC 4180 field into `out`.
fn write_csv_field(out: &mut String, field: &str, opts: &CsvOptions) {
    let needs_quote = opts.quote_all
        || field.contains(opts.delimiter)
        || field.contains('"')
        || field.contains('\n')
        || field.contains('\r');
    if needs_quote {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
                out.push('"');
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

/// Serialize a slice of string rows to an RFC 4180 CSV/TSV string.
pub fn serialize_rows_to_csv(rows: &[Vec<String>], opts: &CsvOptions) -> String {
    let mut out = String::new();
    if opts.write_bom {
        out.push('\u{FEFF}');
    }
    let line_ending = if opts.use_crlf { "\r\n" } else { "\n" };

    for (r_idx, row) in rows.iter().enumerate() {
        if r_idx > 0 {
            out.push_str(line_ending);
        }
        for (c_idx, field) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push(opts.delimiter);
            }
            write_csv_field(&mut out, field, opts);
        }
    }
    out
}

/// Serialize an HWP [`Table`] into an RFC 4180 CSV/TSV string.
pub fn hwp_table_to_csv(table: &Table, opts: &CsvOptions) -> String {
    let col_count = usize::from(table.col_count);
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(table.rows.len());
    for r in 0..table.rows.len() {
        let mut row_vals = Vec::with_capacity(col_count);
        for c in 0..col_count {
            let text = resolve_cell_anchor(table, r, c)
                .and_then(|(ar, ac)| table.cell(ar, ac))
                .map(crate::model::TableCell::plain_text)
                .unwrap_or_default();
            row_vals.push(text);
        }
        rows.push(row_vals);
    }
    serialize_rows_to_csv(&rows, opts)
}

/// Serialize an HWP [`Table`] into a TSV string.
pub fn hwp_table_to_tsv(table: &Table) -> String {
    hwp_table_to_csv(table, &CsvOptions::tsv())
}

// ---------------------------------------------------------------------------
// JSON-Table Bidirectional Codec
// ---------------------------------------------------------------------------

fn cell_to_json_value(raw: &str, col_type: InferredColumnType, infer_types: bool) -> JsonValue {
    if !infer_types {
        return JsonValue::String(raw.to_string());
    }
    let s = raw.trim();
    if s.is_empty() {
        return JsonValue::Null;
    }
    match col_type {
        InferredColumnType::Boolean => {
            if s.eq_ignore_ascii_case("true") {
                JsonValue::Bool(true)
            } else if s.eq_ignore_ascii_case("false") {
                JsonValue::Bool(false)
            } else {
                JsonValue::String(raw.to_string())
            }
        }
        InferredColumnType::Integer => {
            if let Some(p) = parse_numeric_detailed(s)
                && p.is_integer
                && p.value >= (i64::MIN as f64)
                && p.value <= (i64::MAX as f64)
            {
                return JsonValue::Number(JsonNumber::from(p.value as i64));
            }
            JsonValue::String(raw.to_string())
        }
        InferredColumnType::Float => {
            if let Some(p) = parse_numeric_detailed(s)
                && let Some(num) = JsonNumber::from_f64(p.value)
            {
                return JsonValue::Number(num);
            }
            JsonValue::String(raw.to_string())
        }
        InferredColumnType::Currency
        | InferredColumnType::Percent
        | InferredColumnType::Date
        | InferredColumnType::Text
        | InferredColumnType::Empty => JsonValue::String(raw.to_string()),
    }
}

/// Convert an HWP [`Table`] (row 0 = headers, rows 1.. = records) into JSON object records.
pub fn hwp_table_to_json_records(
    table: &Table,
    infer_types: bool,
) -> Result<Vec<JsonMap<String, JsonValue>>> {
    let col_count = usize::from(table.col_count);
    if table.rows.is_empty() || col_count == 0 {
        return Ok(Vec::new());
    }

    let headers: Vec<String> = (0..col_count)
        .map(|c| {
            let h = resolve_cell_anchor(table, 0, c)
                .and_then(|(ar, ac)| table.cell(ar, ac))
                .map(|cell| cell.plain_text().trim().to_string())
                .unwrap_or_default();
            if h.is_empty() {
                format!("column_{}", c + 1)
            } else {
                h
            }
        })
        .collect();

    let body_rows: Vec<Vec<String>> = (1..table.rows.len())
        .map(|r| {
            (0..col_count)
                .map(|c| {
                    resolve_cell_anchor(table, r, c)
                        .and_then(|(ar, ac)| table.cell(ar, ac))
                        .map(crate::model::TableCell::plain_text)
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();

    let col_types = infer_column_types(&body_rows, col_count);

    let mut records = Vec::with_capacity(body_rows.len());
    for row in &body_rows {
        let mut obj = JsonMap::new();
        for (c, header) in headers.iter().enumerate() {
            let val = row.get(c).map(String::as_str).unwrap_or("");
            obj.insert(
                header.clone(),
                cell_to_json_value(val, col_types[c], infer_types),
            );
        }
        records.push(obj);
    }
    Ok(records)
}

/// Convert an HWP [`Table`] into a JSON array string (`[{...}, ...]`).
pub fn hwp_table_to_json_string(table: &Table, infer_types: bool) -> Result<String> {
    let records = hwp_table_to_json_records(table, infer_types)?;
    let arr: Vec<JsonValue> = records.into_iter().map(JsonValue::Object).collect();
    serde_json::to_string_pretty(&arr).map_err(Hwp2xError::Json)
}

fn json_value_to_cell_string(val: &JsonValue) -> String {
    match val {
        JsonValue::Null => String::new(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Parse a JSON array of record objects (`[{"col": val, ...}, ...]`) into an HWP [`Table`].
pub fn json_records_to_hwp_table(json: &str, total_width: HwpUnit) -> Result<Table> {
    let value: JsonValue = serde_json::from_str(json).map_err(Hwp2xError::Json)?;
    let Some(arr) = value.as_array() else {
        return Err(Hwp2xError::InvalidFormat(
            "JSON table input must be a JSON array of objects".to_string(),
        ));
    };

    if arr.is_empty() {
        return Ok(Table::new_grid(1, 0, 1, total_width));
    }

    // Collect deterministic header order: first object keys in order, then any extra keys encountered
    let mut headers: Vec<String> = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(Hwp2xError::InvalidFormat(format!(
                "JSON table element {idx} is not a JSON object"
            )));
        };
        for key in obj.keys() {
            if !headers.iter().any(|h| h == key) {
                headers.push(key.clone());
            }
        }
    }

    if headers.is_empty() {
        return Ok(Table::new_grid(1, 0, 1, total_width));
    }

    let col_count = headers.len();
    let total_rows = 1 + arr.len();
    let mut table = Table::new_grid(1, total_rows as u16, col_count as u16, total_width);

    for (c, h) in headers.iter().enumerate() {
        if let Some(cell) = table.cell_mut(0, c) {
            cell.paragraphs = vec![Paragraph::from_text(h.clone())];
            cell.is_header = true;
        }
    }

    for (r_idx, item) in arr.iter().enumerate() {
        if let Some(obj) = item.as_object() {
            for (c, h) in headers.iter().enumerate() {
                let text = obj
                    .get(h)
                    .map(json_value_to_cell_string)
                    .unwrap_or_default();
                if let Some(cell) = table.cell_mut(r_idx + 1, c) {
                    cell.paragraphs = vec![Paragraph::from_text(text)];
                    cell.is_header = false;
                }
            }
        }
    }

    Ok(table)
}

/// Convert CSV/TSV text directly into a JSON array of objects string.
pub fn csv_to_json_string(input: &str, opts: &CsvOptions, infer_types: bool) -> Result<String> {
    let table = csv_to_hwp_table(input, opts, HwpUnit::from_mm(160.0))?;
    hwp_table_to_json_string(&table, infer_types)
}

/// Convert a JSON array of objects string directly into RFC 4180 CSV/TSV text.
pub fn json_to_csv_string(json: &str, opts: &CsvOptions) -> Result<String> {
    let table = json_records_to_hwp_table(json, HwpUnit::from_mm(160.0))?;
    Ok(hwp_table_to_csv(&table, opts))
}
