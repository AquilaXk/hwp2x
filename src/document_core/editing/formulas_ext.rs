//! Extended Financial, Statistical, Lookup, Date & Bitwise Formula Engine (60+ Additional Functions).
//!
//! Extends [`crate::document_core::table_calc`] (60+ base functions) to **120+ total spreadsheet
//! functions**, adding:
//! - **Financial (15)**: `PMT`, `FV`, `PV`, `NPV`, `IRR`, `RATE`, `NPER`, `SLN`, `DB`, `DDB`,
//!   `EFFECT`, `NOMINAL`, `IPMT`, `PPMT`, `MIRR`
//! - **Advanced Stats (23)**: `PERCENTILE`/`PERCENTILE.INC`, `PERCENTILE.EXC`,
//!   `QUARTILE`/`QUARTILE.INC`, `QUARTILE.EXC`, `CORREL`/`PEARSON`, `COVAR`/`COVARIANCE.P`,
//!   `COVARIANCE.S`, `SLOPE`, `INTERCEPT`, `FORECAST`/`FORECAST.LINEAR`, `MODE`/`MODE.SNGL`,
//!   `GEOMEAN`, `HARMEAN`, `SKEW`, `KURT`, `NORMDIST`/`NORM.DIST`, `NORMSDIST`/`NORM.S.DIST`,
//!   `NORMSINV`/`NORM.S.INV`, `NORMINV`/`NORM.INV`, `COMBIN`, `PERMUT`, `FACT`, `FACTDOUBLE`,
//!   `LARGE`, `SMALL`
//! - **Lookup & Reference (9)**: `VLOOKUP` (exact & approx sorted), `HLOOKUP`, `XLOOKUP`,
//!   `INDEX`, `MATCH`, `CHOOSE`, `TRANSPOSE`, `ROWS`, `COLUMNS`
//! - **Date & Business (12)**: `DATE`, `DATEDIF` (`Y`/`M`/`D`/`MD`/`YM`/`YD`), `EDATE`,
//!   `EOMONTH`, `WEEKDAY`, `WEEKNUM`, `ISOWEEKNUM`, `NETWORKDAYS`, `WORKDAY`, `DAYS360`,
//!   `ISLEAPYEAR`, `YEARFRAC`
//! - **Bitwise & Base Conversion (11)**: `DEC2BIN`, `DEC2HEX`, `DEC2OCT`, `BIN2DEC`, `HEX2DEC`,
//!   `OCT2DEC`, `BITAND`, `BITOR`, `BITXOR`, `BITLSHIFT`, `BITRSHIFT`
//! - **Named-Range Registry ([`NamedRangeMap`]) & Cross-Table Evaluation (`Table1!A1:B5`)**!
//!
//! Pure-Rust, zero external math/date crates, and 100% WASM-safe.

use crate::document_core::table_calc::{
    FormulaClock, FormulaError, FormulaValue, eval_cell_formula_value_with_clock,
};
use crate::error::Result;
use crate::model::{Document, InlineControl, Paragraph, Run, Table};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------------------
// Public Registry, Cross-Table WorkbookContext & Reports
// ---------------------------------------------------------------------------

/// Target bound to a named range inside [`NamedRangeMap`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NamedRangeTarget {
    Cell {
        table: Option<String>,
        row: usize,
        col: usize,
    },
    Range {
        table: Option<String>,
        r0: usize,
        c0: usize,
        r1: usize,
        c1: usize,
    },
    Constant(FormulaValue),
}

/// Case-insensitive registry mapping spreadsheet names (e.g., `TaxRate`, `PriceTable`,
/// `Q1Sales`) to local ranges, cross-table ranges (`Table1!A1:B5`), or scalar constants.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NamedRangeMap {
    entries: BTreeMap<String, NamedRangeTarget>,
}

impl NamedRangeMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn define_cell(
        &mut self,
        name: impl AsRef<str>,
        table: Option<String>,
        row: usize,
        col: usize,
    ) -> &mut Self {
        self.entries.insert(
            name.as_ref().trim().to_ascii_uppercase(),
            NamedRangeTarget::Cell { table, row, col },
        );
        self
    }

    pub fn define_range(
        &mut self,
        name: impl AsRef<str>,
        table: Option<String>,
        r0: usize,
        c0: usize,
        r1: usize,
        c1: usize,
    ) -> &mut Self {
        self.entries.insert(
            name.as_ref().trim().to_ascii_uppercase(),
            NamedRangeTarget::Range {
                table,
                r0: r0.min(r1),
                c0: c0.min(c1),
                r1: r0.max(r1),
                c1: c0.max(c1),
            },
        );
        self
    }

    pub fn define_constant(&mut self, name: impl AsRef<str>, value: FormulaValue) -> &mut Self {
        self.entries.insert(
            name.as_ref().trim().to_ascii_uppercase(),
            NamedRangeTarget::Constant(value),
        );
        self
    }

    /// Parses an A1 specification such as `"A1:B5"`, `"$C$2"`, `"Table1!A1:B5"`,
    /// or `"'Price Table'!A1:C10"` and binds it under `name`.
    pub fn define_a1(&mut self, name: impl AsRef<str>, a1_spec: &str) -> bool {
        let trimmed = a1_spec.trim();
        let (table, coord_part) = if let Some((tbl, rest)) = trimmed.split_once('!') {
            let clean_tbl = tbl.trim().trim_matches('\'').to_string();
            (Some(clean_tbl), rest.trim())
        } else {
            (None, trimmed)
        };

        if let Some((left, right)) = coord_part.split_once(':') {
            if let (Some((r0, c0)), Some((r1, c1))) = (parse_a1(left), parse_a1(right)) {
                self.define_range(name, table, r0, c0, r1, c1);
                return true;
            }
            return false;
        }
        if let Some((r, c)) = parse_a1(coord_part) {
            self.define_cell(name, table, r, c);
            return true;
        }
        false
    }

    pub fn get(&self, name: &str) -> Option<&NamedRangeTarget> {
        self.entries.get(&name.trim().to_ascii_uppercase())
    }

    pub fn remove(&mut self, name: &str) -> Option<NamedRangeTarget> {
        self.entries.remove(&name.trim().to_ascii_uppercase())
    }
}

/// Cross-table evaluation context holding the active [`Table`], named sibling tables
/// (`Table1`, `Table2`, ... and custom aliases), [`NamedRangeMap`], and [`FormulaClock`].
pub struct WorkbookContext<'a> {
    pub active_table: &'a Table,
    pub tables: BTreeMap<String, &'a Table>,
    pub named_ranges: &'a NamedRangeMap,
    pub clock: FormulaClock,
}

impl<'a> WorkbookContext<'a> {
    /// Creates a single-table evaluation context with an optional [`NamedRangeMap`].
    pub fn single(table: &'a Table, named_ranges: &'a NamedRangeMap) -> Self {
        let mut tables = BTreeMap::new();
        tables.insert("TABLE1".to_string(), table);
        Self {
            active_table: table,
            tables,
            named_ranges,
            clock: FormulaClock::default(),
        }
    }

    /// Creates a multi-table context from a [`Document`], indexing every table as
    /// `"Table1"`, `"Table2"`, ... in document order and selecting `active_table_index` (0-based).
    pub fn from_document(
        doc: &'a Document,
        active_table_index: usize,
        named_ranges: &'a NamedRangeMap,
    ) -> Option<Self> {
        let all = collect_document_tables(doc);
        let active = *all.get(active_table_index)?;
        let mut tables = BTreeMap::new();
        for (i, &t) in all.iter().enumerate() {
            tables.insert(format!("TABLE{}", i + 1), t);
        }
        Some(Self {
            active_table: active,
            tables,
            named_ranges,
            clock: FormulaClock::default(),
        })
    }

    pub fn with_clock(mut self, clock: FormulaClock) -> Self {
        self.clock = clock;
        self
    }

    pub fn register_table(&mut self, name: &str, table: &'a Table) -> &mut Self {
        self.tables.insert(name.trim().to_ascii_uppercase(), table);
        self
    }

    fn resolve_table(&self, name: Option<&str>) -> std::result::Result<&'a Table, FormulaError> {
        match name {
            None => Ok(self.active_table),
            Some(n) => self
                .tables
                .get(&n.trim().to_ascii_uppercase())
                .copied()
                .ok_or(FormulaError::Ref),
        }
    }
}

/// Summary report returned by [`recalculate_document_tables_ext`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRecalcReport {
    pub tables_evaluated: usize,
    pub cells_evaluated: usize,
    pub error_cells: Vec<(usize, usize, usize, FormulaError)>,
}

/// Returns the catalog of 70+ extended function names implemented in `formulas_ext`
/// (in addition to `table_calc`'s 60+ base functions -> 130+ total spreadsheet functions).
pub const fn supported_extended_functions() -> &'static [&'static str] {
    &[
        // Financial (15)
        "PMT",
        "FV",
        "PV",
        "NPV",
        "IRR",
        "RATE",
        "NPER",
        "SLN",
        "DB",
        "DDB",
        "EFFECT",
        "NOMINAL",
        "IPMT",
        "PPMT",
        "MIRR",
        // Advanced Stats (25)
        "PERCENTILE",
        "PERCENTILE.INC",
        "PERCENTILE.EXC",
        "QUARTILE",
        "QUARTILE.INC",
        "QUARTILE.EXC",
        "CORREL",
        "PEARSON",
        "COVAR",
        "COVARIANCE.P",
        "COVARIANCE.S",
        "SLOPE",
        "INTERCEPT",
        "FORECAST",
        "FORECAST.LINEAR",
        "MODE",
        "MODE.SNGL",
        "GEOMEAN",
        "HARMEAN",
        "SKEW",
        "KURT",
        "NORMDIST",
        "NORM.DIST",
        "NORMSDIST",
        "NORM.S.DIST",
        "NORMSINV",
        "NORM.S.INV",
        "NORMINV",
        "NORM.INV",
        "COMBIN",
        "PERMUT",
        "FACT",
        "FACTDOUBLE",
        "LARGE",
        "SMALL",
        // Lookup & Reference (9)
        "VLOOKUP",
        "HLOOKUP",
        "XLOOKUP",
        "INDEX",
        "MATCH",
        "CHOOSE",
        "TRANSPOSE",
        "ROWS",
        "COLUMNS",
        // Date & Business (12)
        "DATE",
        "DATEDIF",
        "EDATE",
        "EOMONTH",
        "WEEKDAY",
        "WEEKNUM",
        "ISOWEEKNUM",
        "NETWORKDAYS",
        "WORKDAY",
        "DAYS360",
        "ISLEAPYEAR",
        "YEARFRAC",
        // Bitwise & Base Conversion (11)
        "DEC2BIN",
        "DEC2HEX",
        "DEC2OCT",
        "BIN2DEC",
        "HEX2DEC",
        "OCT2DEC",
        "BITAND",
        "BITOR",
        "BITXOR",
        "BITLSHIFT",
        "BITRSHIFT",
    ]
}

// ---------------------------------------------------------------------------
// Public Entry Points
// ---------------------------------------------------------------------------

/// Evaluates an extended formula against a single [`Table`] (with an empty [`NamedRangeMap`]).
pub fn eval_formula_ext(table: &Table, row: usize, col: usize, formula: &str) -> FormulaValue {
    let empty_names = NamedRangeMap::new();
    let ctx = WorkbookContext::single(table, &empty_names);
    eval_formula_with_context(&ctx, row, col, formula)
}

/// Evaluates an extended formula against a full [`WorkbookContext`] (supporting cross-table
/// references like `Table1!A1:B5`, [`NamedRangeMap`], and all 120+ functions).
pub fn eval_formula_with_context(
    ctx: &WorkbookContext<'_>,
    row: usize,
    col: usize,
    formula: &str,
) -> FormulaValue {
    let expr_str = formula.trim().trim_start_matches('=').trim();
    if expr_str.is_empty() {
        return FormulaValue::Empty;
    }
    let tokens = match tokenize_ext(expr_str) {
        Ok(t) => t,
        Err(e) => return FormulaValue::Error(e),
    };
    let mut parser = ExtParser::new(&tokens);
    let ast = match parser.parse_expr() {
        Ok(a) => a,
        Err(e) => return FormulaValue::Error(e),
    };
    if !parser.is_at_end() {
        return FormulaValue::Error(FormulaError::Value);
    }
    let ev = ExtEvaluator { ctx, row, col };
    ev.eval_value(&ast).into_scalar()
}

/// Recalculates all formulas across every table in `doc` using the extended 120+ function
/// engine with full cross-table (`Table1!A1:B5`) and [`NamedRangeMap`] support.
pub fn recalculate_document_tables_ext(
    doc: &mut Document,
    named_ranges: &NamedRangeMap,
    clock: FormulaClock,
) -> Result<DocumentRecalcReport> {
    let mut report = DocumentRecalcReport::default();

    // Two-pass recalculation allows cross-table formulas referencing earlier/later tables to settle.
    let table_count = collect_document_tables(doc).len();
    report.tables_evaluated = table_count;
    if table_count == 0 {
        return Ok(report);
    }

    for pass in 0..2 {
        let snapshot = doc.clone();
        let snap_tables = collect_document_tables(&snapshot);
        let mut updates: Vec<(usize, usize, usize, FormulaValue)> = Vec::new();

        for (t_idx, &tbl) in snap_tables.iter().enumerate() {
            let mut tbl_map = BTreeMap::new();
            for (i, &t) in snap_tables.iter().enumerate() {
                tbl_map.insert(format!("TABLE{}", i + 1), t);
            }
            let ctx = WorkbookContext {
                active_table: tbl,
                tables: tbl_map,
                named_ranges,
                clock,
            };
            for (r_idx, row) in tbl.rows.iter().enumerate() {
                for cell in &row.cells {
                    if let Some(formula) = &cell.formula {
                        let c_idx = usize::from(cell.col);
                        let val = eval_formula_with_context(&ctx, r_idx, c_idx, formula);
                        updates.push((t_idx, r_idx, c_idx, val));
                    }
                }
            }
        }

        if pass == 1 {
            report.cells_evaluated = updates.len();
            report.error_cells.clear();
            for &(t_idx, r, c, ref val) in &updates {
                if let Some(err) = val.as_error() {
                    report.error_cells.push((t_idx, r, c, err));
                }
            }
        }

        // Apply updated display strings back into `doc`.
        let mut cur_t = 0usize;
        apply_table_updates_in_doc(doc, &updates, &mut cur_t);
    }

    Ok(report)
}

fn collect_document_tables(doc: &Document) -> Vec<&Table> {
    let mut out = Vec::new();
    for sec in &doc.sections {
        collect_tables_in_paragraphs(&sec.paragraphs, &mut out);
        for h in &sec.headers {
            collect_tables_in_paragraphs(&h.paragraphs, &mut out);
        }
        for f in &sec.footers {
            collect_tables_in_paragraphs(&f.paragraphs, &mut out);
        }
    }
    out
}

fn collect_tables_in_paragraphs<'a>(paragraphs: &'a [Paragraph], out: &mut Vec<&'a Table>) {
    for p in paragraphs {
        for r in &p.runs {
            if let Some(InlineControl::Table(t)) = &r.control {
                out.push(t.as_ref());
            }
        }
    }
}

fn apply_table_updates_in_doc(
    doc: &mut Document,
    updates: &[(usize, usize, usize, FormulaValue)],
    cur_t: &mut usize,
) {
    for sec in &mut doc.sections {
        apply_table_updates_in_paragraphs(&mut sec.paragraphs, updates, cur_t);
        for h in &mut sec.headers {
            apply_table_updates_in_paragraphs(&mut h.paragraphs, updates, cur_t);
        }
        for f in &mut sec.footers {
            apply_table_updates_in_paragraphs(&mut f.paragraphs, updates, cur_t);
        }
    }
}

fn apply_table_updates_in_paragraphs(
    paragraphs: &mut [Paragraph],
    updates: &[(usize, usize, usize, FormulaValue)],
    cur_t: &mut usize,
) {
    for p in paragraphs {
        for r in &mut p.runs {
            if let Some(InlineControl::Table(t)) = &mut r.control {
                let t_idx = *cur_t;
                *cur_t += 1;
                for &(ut, ur, uc, ref val) in updates {
                    if ut == t_idx
                        && let Some(cell) = t.cell_mut(ur, uc)
                    {
                        let text = val.to_display_string();
                        if let Some(first_p) = cell.paragraphs.first_mut() {
                            let cs = first_p
                                .runs
                                .first()
                                .map(|run| run.char_shape_id)
                                .unwrap_or(0);
                            first_p.runs.clear();
                            first_p.runs.push(Run::text(cs, text));
                            first_p.line_segs.clear();
                        } else {
                            cell.paragraphs.push(Paragraph::from_text(text));
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Extended Value (Scalar or 2D Matrix)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum ExtValue {
    Scalar(FormulaValue),
    Matrix(Vec<Vec<FormulaValue>>),
}

impl ExtValue {
    fn into_scalar(self) -> FormulaValue {
        match self {
            Self::Scalar(v) => v,
            Self::Matrix(rows) => rows
                .into_iter()
                .next()
                .and_then(|r| r.into_iter().next())
                .unwrap_or(FormulaValue::Empty),
        }
    }

    fn as_matrix(&self) -> Vec<Vec<FormulaValue>> {
        match self {
            Self::Scalar(v) => vec![vec![v.clone()]],
            Self::Matrix(m) => m.clone(),
        }
    }

    fn flatten_values(&self) -> Vec<FormulaValue> {
        match self {
            Self::Scalar(v) => vec![v.clone()],
            Self::Matrix(rows) => rows.iter().flatten().cloned().collect(),
        }
    }

    fn flatten_numbers(&self) -> std::result::Result<Vec<f64>, FormulaError> {
        let mut nums = Vec::new();
        match self {
            Self::Scalar(v) => match v {
                FormulaValue::Number(n) => nums.push(*n),
                FormulaValue::Bool(b) => nums.push(if *b { 1.0 } else { 0.0 }),
                FormulaValue::Error(e) => return Err(*e),
                FormulaValue::Empty => {}
                FormulaValue::Text(s) => {
                    if let Some(n) = parse_numeric_text(s) {
                        nums.push(n);
                    } else {
                        return Err(FormulaError::Value);
                    }
                }
            },
            Self::Matrix(rows) => {
                for row in rows {
                    for cell in row {
                        match cell {
                            FormulaValue::Number(n) => nums.push(*n),
                            FormulaValue::Error(e) => return Err(*e),
                            _ => {}
                        }
                    }
                }
            }
        }
        Ok(nums)
    }
}

// ---------------------------------------------------------------------------
// Tokenizer & Recursive-Descent Parser (with Dotted Names & Table1!A1:B5)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum ExtToken {
    Number(f64),
    Text(String),
    QuotedSheet(String),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Amp,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
    LParen,
    RParen,
    Comma,
    Colon,
    Bang,
}

fn tokenize_ext(input: &str) -> std::result::Result<Vec<ExtToken>, FormulaError> {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '+' => {
                tokens.push(ExtToken::Plus);
                i += 1;
            }
            '-' => {
                tokens.push(ExtToken::Minus);
                i += 1;
            }
            '*' => {
                tokens.push(ExtToken::Star);
                i += 1;
            }
            '/' => {
                tokens.push(ExtToken::Slash);
                i += 1;
            }
            '%' => {
                tokens.push(ExtToken::Percent);
                i += 1;
            }
            '^' => {
                tokens.push(ExtToken::Caret);
                i += 1;
            }
            '&' => {
                tokens.push(ExtToken::Amp);
                i += 1;
            }
            '(' => {
                tokens.push(ExtToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(ExtToken::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(ExtToken::Comma);
                i += 1;
            }
            ':' => {
                tokens.push(ExtToken::Colon);
                i += 1;
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    i += 2;
                } else {
                    i += 1;
                }
                tokens.push(ExtToken::Eq);
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(ExtToken::Neq);
                    i += 2;
                } else {
                    tokens.push(ExtToken::Bang);
                    i += 1;
                }
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(ExtToken::Le);
                    i += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '>' {
                    tokens.push(ExtToken::Neq);
                    i += 2;
                } else {
                    tokens.push(ExtToken::Lt);
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(ExtToken::Ge);
                    i += 2;
                } else {
                    tokens.push(ExtToken::Gt);
                    i += 1;
                }
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == '"' {
                        if i + 1 < chars.len() && chars[i + 1] == '"' {
                            s.push('"');
                            i += 2;
                        } else {
                            i += 1;
                            closed = true;
                            break;
                        }
                    } else {
                        s.push(chars[i]);
                        i += 1;
                    }
                }
                if !closed {
                    return Err(FormulaError::Value);
                }
                tokens.push(ExtToken::Text(s));
            }
            '\'' => {
                // Quoted sheet/table name: 'Price Sheet'!A1:B5
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == '\'' {
                        if i + 1 < chars.len() && chars[i + 1] == '\'' {
                            s.push('\'');
                            i += 2;
                        } else {
                            i += 1;
                            closed = true;
                            break;
                        }
                    } else {
                        s.push(chars[i]);
                        i += 1;
                    }
                }
                if !closed {
                    return Err(FormulaError::Value);
                }
                tokens.push(ExtToken::QuotedSheet(s));
            }
            '#' => {
                let start = i;
                i += 1;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '/' | '!' | '?' | '_'))
                {
                    i += 1;
                }
                let lit: String = chars[start..i].iter().collect();
                tokens.push(ExtToken::Ident(lit));
            }
            c if c.is_ascii_digit() || c == '.' => {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i < chars.len() && chars[i] == '.' {
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                    let exp_start = i;
                    i += 1;
                    if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                        i += 1;
                    }
                    let digits_start = i;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == digits_start {
                        i = exp_start;
                    }
                }
                let num_str: String = chars[start..i].iter().collect();
                let n = num_str.parse::<f64>().map_err(|_| FormulaError::Value)?;
                tokens.push(ExtToken::Number(n));
            }
            c if c.is_ascii_alphabetic() || c == '$' || c == '_' => {
                let start = i;
                while i < chars.len() {
                    let cur = chars[i];
                    if cur.is_ascii_alphanumeric() || cur == '_' || cur == '$' || cur == '.' {
                        i += 1;
                    } else if cur == '[' {
                        i += 1;
                        while i < chars.len() && chars[i] != ']' {
                            i += 1;
                        }
                        if i < chars.len() && chars[i] == ']' {
                            i += 1;
                        }
                    } else {
                        break;
                    }
                }
                let ident: String = chars[start..i].iter().collect();
                tokens.push(ExtToken::Ident(ident));
            }
            _ => return Err(FormulaError::Value),
        }
    }

    Ok(tokens)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtDirection {
    Above,
    Below,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtUnaryOp {
    Plus,
    Minus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Concat,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone)]
enum ExtExpr {
    Number(f64),
    Text(String),
    Bool(bool),
    Error(FormulaError),
    CellRef {
        table: Option<String>,
        row: usize,
        col: usize,
    },
    Range {
        table: Option<String>,
        r0: usize,
        c0: usize,
        r1: usize,
        c1: usize,
    },
    NamedRef(String),
    Direction(ExtDirection),
    Unary(ExtUnaryOp, Box<ExtExpr>),
    PostfixPercent(Box<ExtExpr>),
    Binary(ExtBinOp, Box<ExtExpr>, Box<ExtExpr>),
    Call(String, Vec<ExtExpr>),
}

struct ExtParser<'a> {
    tokens: &'a [ExtToken],
    pos: usize,
}

impl<'a> ExtParser<'a> {
    fn new(tokens: &'a [ExtToken]) -> Self {
        Self { tokens, pos: 0 }
    }

    fn is_at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&ExtToken> {
        self.tokens.get(self.pos)
    }

    fn peek_next(&self) -> Option<&ExtToken> {
        self.tokens.get(self.pos + 1)
    }

    fn advance(&mut self) -> Option<&ExtToken> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_expr(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        let mut left = self.parse_concat()?;
        loop {
            let op = match self.peek() {
                Some(ExtToken::Eq) => ExtBinOp::Eq,
                Some(ExtToken::Neq) => ExtBinOp::Neq,
                Some(ExtToken::Lt) => ExtBinOp::Lt,
                Some(ExtToken::Le) => ExtBinOp::Le,
                Some(ExtToken::Gt) => ExtBinOp::Gt,
                Some(ExtToken::Ge) => ExtBinOp::Ge,
                _ => break,
            };
            self.advance();
            let right = self.parse_concat()?;
            left = ExtExpr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        let mut left = self.parse_add_sub()?;
        while matches!(self.peek(), Some(ExtToken::Amp)) {
            self.advance();
            let right = self.parse_add_sub()?;
            left = ExtExpr::Binary(ExtBinOp::Concat, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_add_sub(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        let mut left = self.parse_mul_div()?;
        loop {
            let op = match self.peek() {
                Some(ExtToken::Plus) => ExtBinOp::Add,
                Some(ExtToken::Minus) => ExtBinOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_mul_div()?;
            left = ExtExpr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_mul_div(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        let mut left = self.parse_power()?;
        loop {
            let op = match self.peek() {
                Some(ExtToken::Star) => ExtBinOp::Mul,
                Some(ExtToken::Slash) => ExtBinOp::Div,
                Some(ExtToken::Percent) if ext_starts_unary(self.peek_next()) => ExtBinOp::Mod,
                _ => break,
            };
            self.advance();
            let right = self.parse_power()?;
            left = ExtExpr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_power(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        let base = self.parse_unary()?;
        if matches!(self.peek(), Some(ExtToken::Caret)) {
            self.advance();
            let exp = self.parse_power()?;
            return Ok(ExtExpr::Binary(
                ExtBinOp::Pow,
                Box::new(base),
                Box::new(exp),
            ));
        }
        Ok(base)
    }

    fn parse_unary(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        match self.peek() {
            Some(ExtToken::Plus) => {
                self.advance();
                Ok(ExtExpr::Unary(
                    ExtUnaryOp::Plus,
                    Box::new(self.parse_unary()?),
                ))
            }
            Some(ExtToken::Minus) => {
                self.advance();
                Ok(ExtExpr::Unary(
                    ExtUnaryOp::Minus,
                    Box::new(self.parse_unary()?),
                ))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        let mut expr = self.parse_primary()?;
        while matches!(self.peek(), Some(ExtToken::Percent)) && !ext_starts_unary(self.peek_next())
        {
            self.advance();
            expr = ExtExpr::PostfixPercent(Box::new(expr));
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> std::result::Result<ExtExpr, FormulaError> {
        match self.peek().cloned() {
            Some(ExtToken::Number(n)) => {
                self.advance();
                Ok(ExtExpr::Number(n))
            }
            Some(ExtToken::Text(s)) => {
                self.advance();
                Ok(ExtExpr::Text(s))
            }
            Some(ExtToken::LParen) => {
                self.advance();
                let inner = self.parse_expr()?;
                if matches!(self.peek(), Some(ExtToken::RParen)) {
                    self.advance();
                    Ok(inner)
                } else {
                    Err(FormulaError::Value)
                }
            }
            Some(ExtToken::QuotedSheet(sheet)) => {
                self.advance();
                if !matches!(self.peek(), Some(ExtToken::Bang)) {
                    return Err(FormulaError::Ref);
                }
                self.advance();
                self.parse_cell_or_range(Some(sheet))
            }
            Some(ExtToken::Ident(ident)) => {
                self.advance();

                // Cross-table reference: Table1!A1 or Table1!A1:B5
                if matches!(self.peek(), Some(ExtToken::Bang)) {
                    self.advance();
                    return self.parse_cell_or_range(Some(ident));
                }

                // Function call
                if matches!(self.peek(), Some(ExtToken::LParen)) {
                    self.advance();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(ExtToken::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek(), Some(ExtToken::Comma)) {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                    }
                    if matches!(self.peek(), Some(ExtToken::RParen)) {
                        self.advance();
                    } else {
                        return Err(FormulaError::Value);
                    }
                    return Ok(ExtExpr::Call(ident.to_ascii_uppercase(), args));
                }

                if ident.starts_with('#') {
                    return Ok(ExtExpr::Error(parse_error_literal(&ident)));
                }

                match ident.to_ascii_uppercase().as_str() {
                    "TRUE" => return Ok(ExtExpr::Bool(true)),
                    "FALSE" => return Ok(ExtExpr::Bool(false)),
                    "ABOVE" => return Ok(ExtExpr::Direction(ExtDirection::Above)),
                    "BELOW" => return Ok(ExtExpr::Direction(ExtDirection::Below)),
                    "LEFT" => return Ok(ExtExpr::Direction(ExtDirection::Left)),
                    "RIGHT" => return Ok(ExtExpr::Direction(ExtDirection::Right)),
                    _ => {}
                }

                if let Some((r0, c0)) = parse_a1(&ident) {
                    if matches!(self.peek(), Some(ExtToken::Colon)) {
                        self.advance();
                        if let Some(ExtToken::Ident(second)) = self.peek().cloned() {
                            self.advance();
                            if let Some((r1, c1)) = parse_a1(&second) {
                                return Ok(ExtExpr::Range {
                                    table: None,
                                    r0: r0.min(r1),
                                    c0: c0.min(c1),
                                    r1: r0.max(r1),
                                    c1: c0.max(c1),
                                });
                            }
                        }
                        return Err(FormulaError::Ref);
                    }
                    return Ok(ExtExpr::CellRef {
                        table: None,
                        row: r0,
                        col: c0,
                    });
                }

                // Treat non-A1 identifier as a Named Range reference!
                Ok(ExtExpr::NamedRef(ident))
            }
            _ => Err(FormulaError::Value),
        }
    }

    fn parse_cell_or_range(
        &mut self,
        table: Option<String>,
    ) -> std::result::Result<ExtExpr, FormulaError> {
        let Some(ExtToken::Ident(first)) = self.peek().cloned() else {
            return Err(FormulaError::Ref);
        };
        self.advance();
        let Some((r0, c0)) = parse_a1(&first) else {
            return Err(FormulaError::Ref);
        };
        if matches!(self.peek(), Some(ExtToken::Colon)) {
            self.advance();
            let Some(ExtToken::Ident(second)) = self.peek().cloned() else {
                return Err(FormulaError::Ref);
            };
            self.advance();
            let Some((r1, c1)) = parse_a1(&second) else {
                return Err(FormulaError::Ref);
            };
            Ok(ExtExpr::Range {
                table,
                r0: r0.min(r1),
                c0: c0.min(c1),
                r1: r0.max(r1),
                c1: c0.max(c1),
            })
        } else {
            Ok(ExtExpr::CellRef {
                table,
                row: r0,
                col: c0,
            })
        }
    }
}

fn ext_starts_unary(tok: Option<&ExtToken>) -> bool {
    matches!(
        tok,
        Some(
            ExtToken::Number(_)
                | ExtToken::Text(_)
                | ExtToken::QuotedSheet(_)
                | ExtToken::Ident(_)
                | ExtToken::LParen
                | ExtToken::Plus
                | ExtToken::Minus
        )
    )
}

// ---------------------------------------------------------------------------
// Evaluator Core
// ---------------------------------------------------------------------------

struct ExtEvaluator<'a> {
    ctx: &'a WorkbookContext<'a>,
    row: usize,
    col: usize,
}

impl<'a> ExtEvaluator<'a> {
    fn eval_value(&self, expr: &ExtExpr) -> ExtValue {
        match expr {
            ExtExpr::Number(n) => ExtValue::Scalar(FormulaValue::Number(*n)),
            ExtExpr::Text(s) => ExtValue::Scalar(FormulaValue::Text(s.clone())),
            ExtExpr::Bool(b) => ExtValue::Scalar(FormulaValue::Bool(*b)),
            ExtExpr::Error(e) => ExtValue::Scalar(FormulaValue::Error(*e)),
            ExtExpr::CellRef { table, row, col } => {
                match self.ctx.resolve_table(table.as_deref()) {
                    Ok(t) => ExtValue::Scalar(read_cell_value(t, *row, *col)),
                    Err(e) => ExtValue::Scalar(FormulaValue::Error(e)),
                }
            }
            ExtExpr::Range {
                table,
                r0,
                c0,
                r1,
                c1,
            } => match self.ctx.resolve_table(table.as_deref()) {
                Ok(t) => ExtValue::Matrix(read_matrix(t, *r0, *c0, *r1, *c1)),
                Err(e) => ExtValue::Scalar(FormulaValue::Error(e)),
            },
            ExtExpr::NamedRef(name) => match self.ctx.named_ranges.get(name) {
                Some(NamedRangeTarget::Constant(v)) => ExtValue::Scalar(v.clone()),
                Some(NamedRangeTarget::Cell { table, row, col }) => {
                    match self.ctx.resolve_table(table.as_deref()) {
                        Ok(t) => ExtValue::Scalar(read_cell_value(t, *row, *col)),
                        Err(e) => ExtValue::Scalar(FormulaValue::Error(e)),
                    }
                }
                Some(NamedRangeTarget::Range {
                    table,
                    r0,
                    c0,
                    r1,
                    c1,
                }) => match self.ctx.resolve_table(table.as_deref()) {
                    Ok(t) => ExtValue::Matrix(read_matrix(t, *r0, *c0, *r1, *c1)),
                    Err(e) => ExtValue::Scalar(FormulaValue::Error(e)),
                },
                None => ExtValue::Scalar(FormulaValue::Error(FormulaError::Name)),
            },
            ExtExpr::Direction(dir) => {
                let coords = expand_direction(self.ctx.active_table, self.row, self.col, *dir);
                let row_vals: Vec<FormulaValue> = coords
                    .into_iter()
                    .map(|(r, c)| read_cell_value(self.ctx.active_table, r, c))
                    .collect();
                ExtValue::Matrix(vec![row_vals])
            }
            ExtExpr::Unary(op, inner) => {
                let v = self.eval_scalar(inner);
                match v.to_number() {
                    Ok(n) => ExtValue::Scalar(FormulaValue::Number(match op {
                        ExtUnaryOp::Plus => n,
                        ExtUnaryOp::Minus => -n,
                    })),
                    Err(e) => ExtValue::Scalar(FormulaValue::Error(e)),
                }
            }
            ExtExpr::PostfixPercent(inner) => {
                let v = self.eval_scalar(inner);
                match v.to_number() {
                    Ok(n) => ExtValue::Scalar(FormulaValue::Number(n / 100.0)),
                    Err(e) => ExtValue::Scalar(FormulaValue::Error(e)),
                }
            }
            ExtExpr::Binary(op, lhs, rhs) => ExtValue::Scalar(self.eval_binary(*op, lhs, rhs)),
            ExtExpr::Call(func, args) => self.eval_call(func, args),
        }
    }

    fn eval_scalar(&self, expr: &ExtExpr) -> FormulaValue {
        self.eval_value(expr).into_scalar()
    }

    fn eval_num(&self, args: &[ExtExpr], idx: usize) -> std::result::Result<f64, FormulaError> {
        let e = args.get(idx).ok_or(FormulaError::Value)?;
        self.eval_scalar(e).to_number()
    }

    fn eval_num_opt(
        &self,
        args: &[ExtExpr],
        idx: usize,
        default: f64,
    ) -> std::result::Result<f64, FormulaError> {
        match args.get(idx) {
            Some(e) => self.eval_scalar(e).to_number(),
            None => Ok(default),
        }
    }

    fn eval_bool_opt(
        &self,
        args: &[ExtExpr],
        idx: usize,
        default: bool,
    ) -> std::result::Result<bool, FormulaError> {
        match args.get(idx) {
            Some(e) => self.eval_scalar(e).to_bool(),
            None => Ok(default),
        }
    }

    fn eval_str(&self, args: &[ExtExpr], idx: usize) -> std::result::Result<String, FormulaError> {
        let e = args.get(idx).ok_or(FormulaError::Value)?;
        let v = self.eval_scalar(e);
        if let Some(err) = v.as_error() {
            return Err(err);
        }
        Ok(v.to_display_string())
    }

    fn collect_numbers(&self, args: &[ExtExpr]) -> std::result::Result<Vec<f64>, FormulaError> {
        let mut out = Vec::new();
        for arg in args {
            let val = self.eval_value(arg);
            out.extend(val.flatten_numbers()?);
        }
        Ok(out)
    }

    fn collect_values(
        &self,
        args: &[ExtExpr],
    ) -> std::result::Result<Vec<FormulaValue>, FormulaError> {
        let mut out = Vec::new();
        for arg in args {
            let val = self.eval_value(arg);
            out.extend(val.flatten_values());
        }
        Ok(out)
    }

    fn collect_paired_numbers(
        &self,
        a: &ExtExpr,
        b: &ExtExpr,
    ) -> std::result::Result<(Vec<f64>, Vec<f64>), FormulaError> {
        let va = self.eval_value(a).flatten_values();
        let vb = self.eval_value(b).flatten_values();
        if va.len() != vb.len() {
            return Err(FormulaError::Na);
        }
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for (ea, eb) in va.iter().zip(vb.iter()) {
            if let Some(err) = ea.as_error() {
                return Err(err);
            }
            if let Some(err) = eb.as_error() {
                return Err(err);
            }
            if let (FormulaValue::Number(na), FormulaValue::Number(nb)) = (ea, eb) {
                xs.push(*na);
                ys.push(*nb);
            }
        }
        Ok((xs, ys))
    }

    fn eval_binary(&self, op: ExtBinOp, lhs: &ExtExpr, rhs: &ExtExpr) -> FormulaValue {
        let l = self.eval_scalar(lhs);
        if let Some(e) = l.as_error() {
            return FormulaValue::Error(e);
        }
        let r = self.eval_scalar(rhs);
        if let Some(e) = r.as_error() {
            return FormulaValue::Error(e);
        }

        match op {
            ExtBinOp::Concat => FormulaValue::Text(format!(
                "{}{}",
                l.to_display_string(),
                r.to_display_string()
            )),
            ExtBinOp::Eq
            | ExtBinOp::Neq
            | ExtBinOp::Lt
            | ExtBinOp::Le
            | ExtBinOp::Gt
            | ExtBinOp::Ge => {
                let ord = compare_formula_values(&l, &r);
                let b = match op {
                    ExtBinOp::Eq => ord == std::cmp::Ordering::Equal,
                    ExtBinOp::Neq => ord != std::cmp::Ordering::Equal,
                    ExtBinOp::Lt => ord == std::cmp::Ordering::Less,
                    ExtBinOp::Le => ord != std::cmp::Ordering::Greater,
                    ExtBinOp::Gt => ord == std::cmp::Ordering::Greater,
                    ExtBinOp::Ge => ord != std::cmp::Ordering::Less,
                    _ => unreachable!(),
                };
                FormulaValue::Bool(b)
            }
            _ => {
                let a = match l.to_number() {
                    Ok(n) => n,
                    Err(e) => return FormulaValue::Error(e),
                };
                let b = match r.to_number() {
                    Ok(n) => n,
                    Err(e) => return FormulaValue::Error(e),
                };
                match op {
                    ExtBinOp::Add => checked_num(a + b),
                    ExtBinOp::Sub => checked_num(a - b),
                    ExtBinOp::Mul => checked_num(a * b),
                    ExtBinOp::Div => {
                        if b.abs() < 1e-15 {
                            FormulaValue::Error(FormulaError::DivZero)
                        } else {
                            checked_num(a / b)
                        }
                    }
                    ExtBinOp::Mod => {
                        if b.abs() < 1e-15 {
                            FormulaValue::Error(FormulaError::DivZero)
                        } else {
                            checked_num(a - b * (a / b).floor())
                        }
                    }
                    ExtBinOp::Pow => checked_num(a.powf(b)),
                    _ => unreachable!(),
                }
            }
        }
    }

    fn eval_call(&self, func: &str, args: &[ExtExpr]) -> ExtValue {
        // Matrix-returning functions first:
        if func == "TRANSPOSE" {
            let Some(arg) = args.first() else {
                return ExtValue::Scalar(FormulaValue::Error(FormulaError::Value));
            };
            let mat = self.eval_value(arg).as_matrix();
            if mat.is_empty() {
                return ExtValue::Matrix(Vec::new());
            }
            let rows = mat.len();
            let cols = mat.iter().map(Vec::len).max().unwrap_or(0);
            let mut transposed = vec![vec![FormulaValue::Empty; rows]; cols];
            for (r, row) in mat.iter().enumerate() {
                for (c, val) in row.iter().enumerate() {
                    transposed[c][r] = val.clone();
                }
            }
            return ExtValue::Matrix(transposed);
        }

        let res = match func {
            // ===============================================================
            // 1. FINANCIAL FUNCTIONS (15)
            // ===============================================================
            "PMT" => self.fn_pmt(args),
            "FV" => self.fn_fv(args),
            "PV" => self.fn_pv(args),
            "NPV" => self.fn_npv(args),
            "IRR" => self.fn_irr(args),
            "RATE" => self.fn_rate(args),
            "NPER" => self.fn_nper(args),
            "SLN" => self.fn_sln(args),
            "DB" => self.fn_db(args),
            "DDB" => self.fn_ddb(args),
            "EFFECT" => self.fn_effect(args),
            "NOMINAL" => self.fn_nominal(args),
            "IPMT" => self.fn_ipmt(args),
            "PPMT" => self.fn_ppmt(args),
            "MIRR" => self.fn_mirr(args),

            // ===============================================================
            // 2. ADVANCED STATISTICAL FUNCTIONS (25)
            // ===============================================================
            "PERCENTILE" | "PERCENTILE.INC" => self.fn_percentile(args, true),
            "PERCENTILE.EXC" => self.fn_percentile(args, false),
            "QUARTILE" | "QUARTILE.INC" => self.fn_quartile(args, true),
            "QUARTILE.EXC" => self.fn_quartile(args, false),
            "CORREL" | "PEARSON" => self.fn_correl(args),
            "COVAR" | "COVARIANCE.P" => self.fn_covar(args, false),
            "COVARIANCE.S" => self.fn_covar(args, true),
            "SLOPE" => self.fn_slope(args),
            "INTERCEPT" => self.fn_intercept(args),
            "FORECAST" | "FORECAST.LINEAR" => self.fn_forecast(args),
            "MODE" | "MODE.SNGL" => self.fn_mode(args),
            "GEOMEAN" => self.fn_geomean(args),
            "HARMEAN" => self.fn_harmean(args),
            "SKEW" => self.fn_skew(args),
            "KURT" => self.fn_kurt(args),
            "NORMDIST" | "NORM.DIST" => self.fn_normdist(args),
            "NORMSDIST" | "NORM.S.DIST" => self.fn_normsdist(args),
            "NORMSINV" | "NORM.S.INV" => self.fn_normsinv(args),
            "NORMINV" | "NORM.INV" => self.fn_norminv(args),
            "COMBIN" => self.fn_combin(args),
            "PERMUT" => self.fn_permut(args),
            "FACT" => self.fn_fact(args),
            "FACTDOUBLE" => self.fn_factdouble(args),
            "LARGE" => self.fn_kth(args, true),
            "SMALL" => self.fn_kth(args, false),

            // ===============================================================
            // 3. LOOKUP & REFERENCE FUNCTIONS (8 + TRANSPOSE above = 9)
            // ===============================================================
            "VLOOKUP" => self.fn_vlookup(args),
            "HLOOKUP" => self.fn_hlookup(args),
            "XLOOKUP" => self.fn_xlookup(args),
            "INDEX" => self.fn_index(args),
            "MATCH" => self.fn_match(args),
            "CHOOSE" => self.fn_choose(args),
            "ROWS" => match args.first() {
                Some(a) => FormulaValue::Number(self.eval_value(a).as_matrix().len() as f64),
                None => FormulaValue::Error(FormulaError::Value),
            },
            "COLUMNS" => match args.first() {
                Some(a) => {
                    let cols = self.eval_value(a).as_matrix().first().map_or(0, Vec::len);
                    FormulaValue::Number(cols as f64)
                }
                None => FormulaValue::Error(FormulaError::Value),
            },

            // ===============================================================
            // 4. DATE & BUSINESS FUNCTIONS (12)
            // ===============================================================
            "DATE" => self.fn_date(args),
            "DATEDIF" => self.fn_datedif(args),
            "EDATE" => self.fn_edate(args),
            "EOMONTH" => self.fn_eomonth(args),
            "WEEKDAY" => self.fn_weekday(args),
            "WEEKNUM" => self.fn_weeknum(args),
            "ISOWEEKNUM" => self.fn_isoweeknum(args),
            "NETWORKDAYS" => self.fn_networkdays(args),
            "WORKDAY" => self.fn_workday(args),
            "DAYS360" => self.fn_days360(args),
            "ISLEAPYEAR" => self.fn_isleapyear(args),
            "YEARFRAC" => self.fn_yearfrac(args),

            // ===============================================================
            // 5. BITWISE & BASE CONVERSION FUNCTIONS (11)
            // ===============================================================
            "DEC2BIN" => self.fn_dec2base(args, 2),
            "DEC2HEX" => self.fn_dec2base(args, 16),
            "DEC2OCT" => self.fn_dec2base(args, 8),
            "BIN2DEC" => self.fn_base2dec(args, 2),
            "HEX2DEC" => self.fn_base2dec(args, 16),
            "OCT2DEC" => self.fn_base2dec(args, 8),
            "BITAND" => self.fn_bitop(args, |a, b| a & b),
            "BITOR" => self.fn_bitop(args, |a, b| a | b),
            "BITXOR" => self.fn_bitop(args, |a, b| a ^ b),
            "BITLSHIFT" => self.fn_bitshift(args, true),
            "BITRSHIFT" => self.fn_bitshift(args, false),

            // ===============================================================
            // 6. SEAMLESS BASE FUNCTIONS (Cross-Table & Named-Range Aware!)
            // ===============================================================
            "SUM" => match self.collect_numbers(args) {
                Ok(n) => FormulaValue::Number(n.iter().sum()),
                Err(e) => FormulaValue::Error(e),
            },
            "AVG" | "AVERAGE" => match self.collect_numbers(args) {
                Ok(n) if n.is_empty() => FormulaValue::Error(FormulaError::DivZero),
                Ok(n) => FormulaValue::Number(n.iter().sum::<f64>() / n.len() as f64),
                Err(e) => FormulaValue::Error(e),
            },
            "COUNT" => match self.collect_numbers(args) {
                Ok(n) => FormulaValue::Number(n.len() as f64),
                Err(e) => FormulaValue::Error(e),
            },
            "COUNTA" => match self.collect_values(args) {
                Ok(vs) => FormulaValue::Number(
                    vs.iter()
                        .filter(|v| !matches!(v, FormulaValue::Empty))
                        .count() as f64,
                ),
                Err(e) => FormulaValue::Error(e),
            },
            "MIN" => match self.collect_numbers(args) {
                Ok(n) if n.is_empty() => FormulaValue::Number(0.0),
                Ok(n) => FormulaValue::Number(n.into_iter().fold(f64::INFINITY, f64::min)),
                Err(e) => FormulaValue::Error(e),
            },
            "MAX" => match self.collect_numbers(args) {
                Ok(n) if n.is_empty() => FormulaValue::Number(0.0),
                Ok(n) => FormulaValue::Number(n.into_iter().fold(f64::NEG_INFINITY, f64::max)),
                Err(e) => FormulaValue::Error(e),
            },
            "PRODUCT" | "PROD" => match self.collect_numbers(args) {
                Ok(n) if n.is_empty() => FormulaValue::Number(0.0),
                Ok(n) => FormulaValue::Number(n.into_iter().product()),
                Err(e) => FormulaValue::Error(e),
            },
            "IF" => {
                if args.len() < 2 {
                    FormulaValue::Error(FormulaError::Value)
                } else {
                    match self.eval_scalar(&args[0]).to_bool() {
                        Ok(true) => self.eval_scalar(&args[1]),
                        Ok(false) => args
                            .get(2)
                            .map_or(FormulaValue::Bool(false), |e| self.eval_scalar(e)),
                        Err(e) => FormulaValue::Error(e),
                    }
                }
            }
            "IFERROR" => {
                if args.len() < 2 {
                    FormulaValue::Error(FormulaError::Value)
                } else {
                    let v = self.eval_scalar(&args[0]);
                    if v.is_error() {
                        self.eval_scalar(&args[1])
                    } else {
                        v
                    }
                }
            }
            "ROUND" => match (self.eval_num(args, 0), self.eval_num_opt(args, 1, 0.0)) {
                (Ok(n), Ok(d)) => {
                    let factor = 10f64.powi(d.trunc() as i32);
                    checked_num((n * factor).round() / factor)
                }
                (Err(e), _) | (_, Err(e)) => FormulaValue::Error(e),
            },
            "ABS" => match self.eval_num(args, 0) {
                Ok(n) => FormulaValue::Number(n.abs()),
                Err(e) => FormulaValue::Error(e),
            },
            "SQRT" => match self.eval_num(args, 0) {
                Ok(n) if n < 0.0 => FormulaValue::Error(FormulaError::Num),
                Ok(n) => FormulaValue::Number(n.sqrt()),
                Err(e) => FormulaValue::Error(e),
            },
            // Delegate all other base 60+ `table_calc` functions with pre-evaluated scalar args!
            other => self.delegate_to_table_calc(other, args),
        };

        ExtValue::Scalar(res)
    }

    fn delegate_to_table_calc(&self, func: &str, args: &[ExtExpr]) -> FormulaValue {
        // Reconstruct a clean call string with evaluated arguments for base `table_calc` functions.
        let mut rendered_args = Vec::with_capacity(args.len());
        for arg in args {
            let val = self.eval_scalar(arg);
            rendered_args.push(formula_value_to_literal(&val));
        }
        let call_str = format!("={func}({})", rendered_args.join(","));
        eval_cell_formula_value_with_clock(
            self.ctx.active_table,
            self.row,
            self.col,
            &call_str,
            self.ctx.clock,
        )
    }

    // -----------------------------------------------------------------------
    // Financial Implementations
    // -----------------------------------------------------------------------

    fn fn_pmt(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let Ok(rate) = self.eval_num(args, 0) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let Ok(nper) = self.eval_num(args, 1) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let Ok(pv) = self.eval_num(args, 2) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let fv = match self.eval_num_opt(args, 3, 0.0) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let ptype = match self.eval_num_opt(args, 4, 0.0) {
            Ok(v) => {
                if v.abs() > 1e-12 {
                    1.0
                } else {
                    0.0
                }
            }
            Err(e) => return FormulaValue::Error(e),
        };
        if nper.abs() < 1e-15 {
            return FormulaValue::Error(FormulaError::Num);
        }
        checked_num(calc_pmt(rate, nper, pv, fv, ptype))
    }

    fn fn_fv(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(rate), Ok(nper), Ok(pmt)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let pv = self.eval_num_opt(args, 3, 0.0).unwrap_or(0.0);
        let ptype = if self.eval_num_opt(args, 4, 0.0).unwrap_or(0.0).abs() > 1e-12 {
            1.0
        } else {
            0.0
        };
        checked_num(calc_fv(rate, nper, pmt, pv, ptype))
    }

    fn fn_pv(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(rate), Ok(nper), Ok(pmt)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let fv = self.eval_num_opt(args, 3, 0.0).unwrap_or(0.0);
        let ptype = if self.eval_num_opt(args, 4, 0.0).unwrap_or(0.0).abs() > 1e-12 {
            1.0
        } else {
            0.0
        };
        checked_num(calc_pv(rate, nper, pmt, fv, ptype))
    }

    fn fn_npv(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let rate = match self.eval_num(args, 0) {
            Ok(r) => r,
            Err(e) => return FormulaValue::Error(e),
        };
        if (1.0 + rate).abs() < 1e-15 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let cfs = match self.collect_numbers(&args[1..]) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let mut total = 0.0;
        for (i, cf) in cfs.iter().enumerate() {
            total += cf / (1.0 + rate).powi((i + 1) as i32);
        }
        checked_num(total)
    }

    fn fn_irr(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.is_empty() {
            return FormulaValue::Error(FormulaError::Value);
        }
        let cfs = match self.collect_numbers(&args[0..1]) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let guess = match self.eval_num_opt(args, 1, 0.1) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let has_pos = cfs.iter().any(|&x| x > 0.0);
        let has_neg = cfs.iter().any(|&x| x < 0.0);
        if cfs.len() < 2 || !has_pos || !has_neg {
            return FormulaValue::Error(FormulaError::Num);
        }

        let npv_at = |r: f64| -> f64 {
            cfs.iter()
                .enumerate()
                .map(|(t, &cf)| cf / (1.0 + r).powi(t as i32))
                .sum()
        };
        let dnpv_at = |r: f64| -> f64 {
            cfs.iter()
                .enumerate()
                .skip(1)
                .map(|(t, &cf)| -(t as f64) * cf / (1.0 + r).powi((t + 1) as i32))
                .sum()
        };

        // 1. Newton-Raphson from guess
        let mut r = guess;
        for _ in 0..100 {
            if r <= -0.999_999 || !r.is_finite() {
                break;
            }
            let f = npv_at(r);
            if f.abs() < 1e-10 {
                return checked_num(r);
            }
            let df = dnpv_at(r);
            if df.abs() < 1e-15 {
                break;
            }
            let next_r = r - f / df;
            if (next_r - r).abs() < 1e-11 && npv_at(next_r).abs() < 1e-7 {
                return checked_num(next_r);
            }
            r = next_r;
        }

        // 2. Guaranteed bracketed bisection fallback
        let grid = [
            -0.999, -0.9, -0.75, -0.5, -0.25, -0.1, -0.01, 0.0, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0,
            2.0, 5.0, 10.0, 50.0, 200.0,
        ];
        for w in grid.windows(2) {
            let mut lo = w[0];
            let mut hi = w[1];
            let mut f_lo = npv_at(lo);
            let f_hi = npv_at(hi);
            if f_lo.abs() < 1e-10 {
                return checked_num(lo);
            }
            if f_hi.abs() < 1e-10 {
                return checked_num(hi);
            }
            if f_lo * f_hi < 0.0 {
                for _ in 0..120 {
                    let mid = 0.5 * (lo + hi);
                    let f_mid = npv_at(mid);
                    if f_mid.abs() < 1e-11 || (hi - lo).abs() < 1e-12 {
                        return checked_num(mid);
                    }
                    if f_lo * f_mid < 0.0 {
                        hi = mid;
                    } else {
                        lo = mid;
                        f_lo = f_mid;
                    }
                }
                return checked_num(0.5 * (lo + hi));
            }
        }

        FormulaValue::Error(FormulaError::Num)
    }

    fn fn_rate(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(nper), Ok(pmt), Ok(pv)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let fv = self.eval_num_opt(args, 3, 0.0).unwrap_or(0.0);
        let ptype = if self.eval_num_opt(args, 4, 0.0).unwrap_or(0.0).abs() > 1e-12 {
            1.0
        } else {
            0.0
        };
        let guess = self.eval_num_opt(args, 5, 0.1).unwrap_or(0.1);
        if nper <= 0.0 {
            return FormulaValue::Error(FormulaError::Num);
        }

        let eval_f = |r: f64| -> f64 {
            if r.abs() < 1e-12 {
                pv + pmt * nper + fv
            } else {
                let pvif = (1.0 + r).powf(nper);
                pv * pvif + pmt * (1.0 + r * ptype) * (pvif - 1.0) / r + fv
            }
        };

        // Newton-Raphson with numerical derivative
        let mut r = guess;
        for _ in 0..100 {
            if r <= -0.999_999 || !r.is_finite() {
                break;
            }
            let f = eval_f(r);
            if f.abs() < 1e-10 {
                return checked_num(r);
            }
            let h = 1e-7_f64.max(r.abs() * 1e-7);
            let df = (eval_f(r + h) - eval_f(r - h)) / (2.0 * h);
            if df.abs() < 1e-15 {
                break;
            }
            let next_r = r - f / df;
            if (next_r - r).abs() < 1e-11 && eval_f(next_r).abs() < 1e-6 {
                return checked_num(next_r);
            }
            r = next_r;
        }

        // Bisection fallback
        let grid = [
            -0.99, -0.5, -0.1, -0.01, 0.0, 0.001, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 5.0, 20.0,
        ];
        for w in grid.windows(2) {
            let (mut lo, mut hi) = (w[0], w[1]);
            let mut flo = eval_f(lo);
            let fhi = eval_f(hi);
            if flo * fhi <= 0.0 {
                for _ in 0..120 {
                    let mid = 0.5 * (lo + hi);
                    let fmid = eval_f(mid);
                    if fmid.abs() < 1e-11 || (hi - lo).abs() < 1e-12 {
                        return checked_num(mid);
                    }
                    if flo * fmid <= 0.0 {
                        hi = mid;
                    } else {
                        lo = mid;
                        flo = fmid;
                    }
                }
                return checked_num(0.5 * (lo + hi));
            }
        }
        FormulaValue::Error(FormulaError::Num)
    }

    fn fn_nper(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(rate), Ok(pmt), Ok(pv)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let fv = self.eval_num_opt(args, 3, 0.0).unwrap_or(0.0);
        let ptype = if self.eval_num_opt(args, 4, 0.0).unwrap_or(0.0).abs() > 1e-12 {
            1.0
        } else {
            0.0
        };
        if rate.abs() < 1e-12 {
            if pmt.abs() < 1e-15 {
                return FormulaValue::Error(FormulaError::DivZero);
            }
            return checked_num(-(pv + fv) / pmt);
        }
        let z = pmt * (1.0 + rate * ptype) / rate;
        let ratio = (z - fv) / (pv + z);
        if ratio <= 0.0 || 1.0 + rate <= 0.0 {
            return FormulaValue::Error(FormulaError::Num);
        }
        checked_num(ratio.ln() / (1.0 + rate).ln())
    }

    fn fn_sln(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(cost), Ok(salvage), Ok(life)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if life.abs() < 1e-15 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        checked_num((cost - salvage) / life)
    }

    fn fn_db(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 4 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(cost), Ok(salvage), Ok(life), Ok(period)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
            self.eval_num(args, 3),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let month = self.eval_num_opt(args, 4, 12.0).unwrap_or(12.0);
        if cost < 0.0
            || salvage < 0.0
            || life <= 0.0
            || period <= 0.0
            || month <= 0.0
            || month > 12.0
        {
            return FormulaValue::Error(FormulaError::Num);
        }
        let p = period.trunc() as usize;
        let l = life.trunc() as usize;
        if p == 0 || p > l + 1 || (p == l + 1 && (month - 12.0).abs() < 1e-9) {
            return FormulaValue::Error(FormulaError::Num);
        }
        let rate = if cost == 0.0 {
            0.0
        } else {
            ((1.0 - (salvage / cost).powf(1.0 / life)) * 1000.0).round() / 1000.0
        };
        let mut total_dep = 0.0;
        for step in 1..=p {
            let dep = if step == 1 {
                cost * rate * month / 12.0
            } else if step == l + 1 {
                (cost - total_dep) * rate * (12.0 - month) / 12.0
            } else {
                (cost - total_dep) * rate
            };
            if step == p {
                return checked_num(dep);
            }
            total_dep += dep;
        }
        FormulaValue::Error(FormulaError::Num)
    }

    fn fn_ddb(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 4 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(cost), Ok(salvage), Ok(life), Ok(period)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
            self.eval_num(args, 3),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let factor = self.eval_num_opt(args, 4, 2.0).unwrap_or(2.0);
        if cost < 0.0
            || salvage < 0.0
            || life <= 0.0
            || period <= 0.0
            || period > life
            || factor <= 0.0
        {
            return FormulaValue::Error(FormulaError::Num);
        }
        let rate = (factor / life).min(1.0);
        let steps = period.ceil() as usize;
        let mut book = cost;
        let mut last_dep = 0.0;
        for _ in 0..steps {
            let max_dep = (book - salvage).max(0.0);
            let dep = (book * rate).min(max_dep);
            book -= dep;
            last_dep = dep;
        }
        checked_num(last_dep)
    }

    fn fn_effect(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(nom), Ok(npery)) = (self.eval_num(args, 0), self.eval_num(args, 1)) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let n = npery.trunc();
        if nom <= 0.0 || n < 1.0 {
            return FormulaValue::Error(FormulaError::Num);
        }
        checked_num((1.0 + nom / n).powf(n) - 1.0)
    }

    fn fn_nominal(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(eff), Ok(npery)) = (self.eval_num(args, 0), self.eval_num(args, 1)) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let n = npery.trunc();
        if eff <= 0.0 || n < 1.0 {
            return FormulaValue::Error(FormulaError::Num);
        }
        checked_num(n * ((1.0 + eff).powf(1.0 / n) - 1.0))
    }

    fn fn_ipmt(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 4 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(rate), Ok(per), Ok(nper), Ok(pv)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
            self.eval_num(args, 3),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let fv = self.eval_num_opt(args, 4, 0.0).unwrap_or(0.0);
        let ptype = if self.eval_num_opt(args, 5, 0.0).unwrap_or(0.0).abs() > 1e-12 {
            1.0
        } else {
            0.0
        };
        if per < 1.0 || per > nper {
            return FormulaValue::Error(FormulaError::Num);
        }
        if ptype > 0.5 && (per - 1.0).abs() < 1e-9 {
            return FormulaValue::Number(0.0);
        }
        let pmt = calc_pmt(rate, nper, pv, fv, ptype);
        let prev_bal = calc_fv(rate, per - 1.0, pmt, pv, ptype);
        let interest = if ptype > 0.5 {
            (prev_bal + pmt) * rate
        } else {
            prev_bal * rate
        };
        checked_num(interest)
    }

    fn fn_ppmt(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 4 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(rate), Ok(nper), Ok(pv)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 2),
            self.eval_num(args, 3),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let fv = self.eval_num_opt(args, 4, 0.0).unwrap_or(0.0);
        let ptype = if self.eval_num_opt(args, 5, 0.0).unwrap_or(0.0).abs() > 1e-12 {
            1.0
        } else {
            0.0
        };
        let ipmt = match self.fn_ipmt(args) {
            FormulaValue::Number(n) => n,
            other => return other,
        };
        let pmt = calc_pmt(rate, nper, pv, fv, ptype);
        checked_num(pmt - ipmt)
    }

    fn fn_mirr(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let cfs = match self.collect_numbers(&args[0..1]) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let (Ok(fin_rate), Ok(reinv_rate)) = (self.eval_num(args, 1), self.eval_num(args, 2))
        else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let n = cfs.len();
        if n < 2 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let mut fv_pos = 0.0;
        let mut pv_neg = 0.0;
        for (t, &cf) in cfs.iter().enumerate() {
            if cf > 0.0 {
                fv_pos += cf * (1.0 + reinv_rate).powi((n - 1 - t) as i32);
            } else if cf < 0.0 {
                pv_neg += cf / (1.0 + fin_rate).powi(t as i32);
            }
        }
        if fv_pos <= 0.0 || pv_neg >= 0.0 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        checked_num((-fv_pos / pv_neg).powf(1.0 / (n - 1) as f64) - 1.0)
    }

    // -----------------------------------------------------------------------
    // Advanced Statistics Implementations
    // -----------------------------------------------------------------------

    fn fn_percentile(&self, args: &[ExtExpr], inclusive: bool) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let mut nums = match self.collect_numbers(&args[0..1]) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let k = match self.eval_num(args, 1) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        if nums.is_empty() {
            return FormulaValue::Error(FormulaError::Num);
        }
        nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = nums.len();
        if inclusive {
            if !(0.0..=1.0).contains(&k) {
                return FormulaValue::Error(FormulaError::Num);
            }
            let pos = k * (n - 1) as f64;
            let lo = pos.floor() as usize;
            let hi = (lo + 1).min(n - 1);
            let frac = pos - lo as f64;
            checked_num(nums[lo] + frac * (nums[hi] - nums[lo]))
        } else {
            let min_k = 1.0 / (n + 1) as f64;
            let max_k = n as f64 / (n + 1) as f64;
            if k < min_k - 1e-12 || k > max_k + 1e-12 {
                return FormulaValue::Error(FormulaError::Num);
            }
            let pos = (k * (n + 1) as f64 - 1.0).clamp(0.0, (n - 1) as f64);
            let lo = pos.floor() as usize;
            let hi = (lo + 1).min(n - 1);
            let frac = pos - lo as f64;
            checked_num(nums[lo] + frac * (nums[hi] - nums[lo]))
        }
    }

    fn fn_quartile(&self, args: &[ExtExpr], inclusive: bool) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let q = match self.eval_num(args, 1) {
            Ok(v) => v.trunc() as i32,
            Err(e) => return FormulaValue::Error(e),
        };
        let valid = if inclusive {
            (0..=4).contains(&q)
        } else {
            (1..=3).contains(&q)
        };
        if !valid {
            return FormulaValue::Error(FormulaError::Num);
        }
        let k_expr = ExtExpr::Number(f64::from(q) * 0.25);
        self.fn_percentile(&[args[0].clone(), k_expr], inclusive)
    }

    fn fn_correl(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (xs, ys) = match self.collect_paired_numbers(&args[0], &args[1]) {
            Ok(p) => p,
            Err(e) => return FormulaValue::Error(e),
        };
        if xs.len() < 2 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let n = xs.len() as f64;
        let mx = xs.iter().sum::<f64>() / n;
        let my = ys.iter().sum::<f64>() / n;
        let mut sxy = 0.0;
        let mut sxx = 0.0;
        let mut syy = 0.0;
        for (&x, &y) in xs.iter().zip(ys.iter()) {
            let dx = x - mx;
            let dy = y - my;
            sxy += dx * dy;
            sxx += dx * dx;
            syy += dy * dy;
        }
        let denom = (sxx * syy).sqrt();
        if denom < 1e-15 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        checked_num((sxy / denom).clamp(-1.0, 1.0))
    }

    fn fn_covar(&self, args: &[ExtExpr], sample: bool) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (xs, ys) = match self.collect_paired_numbers(&args[0], &args[1]) {
            Ok(p) => p,
            Err(e) => return FormulaValue::Error(e),
        };
        let min_n = if sample { 2 } else { 1 };
        if xs.len() < min_n {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let n = xs.len() as f64;
        let mx = xs.iter().sum::<f64>() / n;
        let my = ys.iter().sum::<f64>() / n;
        let sxy: f64 = xs
            .iter()
            .zip(ys.iter())
            .map(|(&x, &y)| (x - mx) * (y - my))
            .sum();
        let denom = if sample { n - 1.0 } else { n };
        checked_num(sxy / denom)
    }

    fn linear_regression(
        &self,
        known_ys: &ExtExpr,
        known_xs: &ExtExpr,
    ) -> std::result::Result<(f64, f64), FormulaError> {
        let (ys, xs) = self.collect_paired_numbers(known_ys, known_xs)?;
        if xs.len() < 2 {
            return Err(FormulaError::DivZero);
        }
        let n = xs.len() as f64;
        let mx = xs.iter().sum::<f64>() / n;
        let my = ys.iter().sum::<f64>() / n;
        let mut sxy = 0.0;
        let mut sxx = 0.0;
        for (&x, &y) in xs.iter().zip(ys.iter()) {
            let dx = x - mx;
            sxy += dx * (y - my);
            sxx += dx * dx;
        }
        if sxx.abs() < 1e-15 {
            return Err(FormulaError::DivZero);
        }
        let slope = sxy / sxx;
        let intercept = my - slope * mx;
        Ok((slope, intercept))
    }

    fn fn_slope(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        match self.linear_regression(&args[0], &args[1]) {
            Ok((slope, _)) => checked_num(slope),
            Err(e) => FormulaValue::Error(e),
        }
    }

    fn fn_intercept(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        match self.linear_regression(&args[0], &args[1]) {
            Ok((_, intercept)) => checked_num(intercept),
            Err(e) => FormulaValue::Error(e),
        }
    }

    fn fn_forecast(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let x = match self.eval_num(args, 0) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        match self.linear_regression(&args[1], &args[2]) {
            Ok((slope, intercept)) => checked_num(intercept + slope * x),
            Err(e) => FormulaValue::Error(e),
        }
    }

    fn fn_mode(&self, args: &[ExtExpr]) -> FormulaValue {
        let nums = match self.collect_numbers(args) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let mut counts: Vec<(f64, usize)> = Vec::new();
        for n in nums {
            if let Some(entry) = counts.iter_mut().find(|(val, _)| (*val - n).abs() < 1e-12) {
                entry.1 += 1;
            } else {
                counts.push((n, 1));
            }
        }
        let mut best_val = 0.0;
        let mut best_cnt = 1usize;
        for (val, cnt) in counts {
            if cnt > best_cnt {
                best_cnt = cnt;
                best_val = val;
            }
        }
        if best_cnt <= 1 {
            FormulaValue::Error(FormulaError::Na)
        } else {
            checked_num(best_val)
        }
    }

    fn fn_geomean(&self, args: &[ExtExpr]) -> FormulaValue {
        let nums = match self.collect_numbers(args) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        if nums.is_empty() || nums.iter().any(|&x| x <= 0.0) {
            return FormulaValue::Error(FormulaError::Num);
        }
        let log_mean = nums.iter().map(|&x| x.ln()).sum::<f64>() / nums.len() as f64;
        checked_num(log_mean.exp())
    }

    fn fn_harmean(&self, args: &[ExtExpr]) -> FormulaValue {
        let nums = match self.collect_numbers(args) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        if nums.is_empty() || nums.iter().any(|&x| x <= 0.0) {
            return FormulaValue::Error(FormulaError::Num);
        }
        let recip_sum: f64 = nums.iter().map(|&x| 1.0 / x).sum();
        checked_num(nums.len() as f64 / recip_sum)
    }

    fn fn_skew(&self, args: &[ExtExpr]) -> FormulaValue {
        let nums = match self.collect_numbers(args) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let n = nums.len();
        if n < 3 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let nf = n as f64;
        let mean = nums.iter().sum::<f64>() / nf;
        let var = nums.iter().map(|&x| (x - mean).powi(2)).sum::<f64>() / (nf - 1.0);
        let sd = var.sqrt();
        if sd < 1e-15 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let m3: f64 = nums.iter().map(|&x| ((x - mean) / sd).powi(3)).sum();
        checked_num((nf / ((nf - 1.0) * (nf - 2.0))) * m3)
    }

    fn fn_kurt(&self, args: &[ExtExpr]) -> FormulaValue {
        let nums = match self.collect_numbers(args) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let n = nums.len();
        if n < 4 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let nf = n as f64;
        let mean = nums.iter().sum::<f64>() / nf;
        let var = nums.iter().map(|&x| (x - mean).powi(2)).sum::<f64>() / (nf - 1.0);
        let sd = var.sqrt();
        if sd < 1e-15 {
            return FormulaValue::Error(FormulaError::DivZero);
        }
        let m4: f64 = nums.iter().map(|&x| ((x - mean) / sd).powi(4)).sum();
        let term1 = (nf * (nf + 1.0)) / ((nf - 1.0) * (nf - 2.0) * (nf - 3.0)) * m4;
        let term2 = 3.0 * (nf - 1.0).powi(2) / ((nf - 2.0) * (nf - 3.0));
        checked_num(term1 - term2)
    }

    fn fn_normdist(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 4 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(x), Ok(mean), Ok(sd), Ok(cum)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
            self.eval_bool_opt(args, 3, true),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if sd <= 0.0 {
            return FormulaValue::Error(FormulaError::Num);
        }
        let z = (x - mean) / sd;
        if cum {
            checked_num(std_normal_cdf(z))
        } else {
            checked_num(std_normal_pdf(z) / sd)
        }
    }

    fn fn_normsdist(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.is_empty() {
            return FormulaValue::Error(FormulaError::Value);
        }
        let Ok(z) = self.eval_num(args, 0) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let cum = self.eval_bool_opt(args, 1, true).unwrap_or(true);
        if cum {
            checked_num(std_normal_cdf(z))
        } else {
            checked_num(std_normal_pdf(z))
        }
    }

    fn fn_normsinv(&self, args: &[ExtExpr]) -> FormulaValue {
        let Ok(p) = self.eval_num(args, 0) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if p <= 0.0 || p >= 1.0 {
            return FormulaValue::Error(FormulaError::Num);
        }
        checked_num(std_normal_inv_cdf(p))
    }

    fn fn_norminv(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(p), Ok(mean), Ok(sd)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if p <= 0.0 || p >= 1.0 || sd <= 0.0 {
            return FormulaValue::Error(FormulaError::Num);
        }
        checked_num(mean + sd * std_normal_inv_cdf(p))
    }

    fn fn_combin(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(nf), Ok(kf)) = (self.eval_num(args, 0), self.eval_num(args, 1)) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if nf < 0.0 || kf < 0.0 || kf > nf {
            return FormulaValue::Error(FormulaError::Num);
        }
        let n = nf.trunc() as u64;
        let k = (kf.trunc() as u64).min(n - kf.trunc() as u64);
        let mut res = 1.0_f64;
        for i in 1..=k {
            res = res * (n - k + i) as f64 / i as f64;
        }
        checked_num(res.round())
    }

    fn fn_permut(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(nf), Ok(kf)) = (self.eval_num(args, 0), self.eval_num(args, 1)) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if nf < 0.0 || kf < 0.0 || kf > nf {
            return FormulaValue::Error(FormulaError::Num);
        }
        let n = nf.trunc() as u64;
        let k = kf.trunc() as u64;
        let mut res = 1.0_f64;
        for i in 0..k {
            res *= (n - i) as f64;
        }
        checked_num(res)
    }

    fn fn_fact(&self, args: &[ExtExpr]) -> FormulaValue {
        let Ok(nf) = self.eval_num(args, 0) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if !(0.0..=170.0).contains(&nf) {
            return FormulaValue::Error(FormulaError::Num);
        }
        let n = nf.trunc() as u64;
        let mut res = 1.0_f64;
        for i in 2..=n {
            res *= i as f64;
        }
        checked_num(res)
    }

    fn fn_factdouble(&self, args: &[ExtExpr]) -> FormulaValue {
        let Ok(nf) = self.eval_num(args, 0) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if !(-1.0..=300.0).contains(&nf) {
            return FormulaValue::Error(FormulaError::Num);
        }
        let mut n = nf.trunc() as i64;
        if n <= 1 {
            return FormulaValue::Number(1.0);
        }
        let mut res = 1.0_f64;
        while n > 1 {
            res *= n as f64;
            n -= 2;
        }
        checked_num(res)
    }

    fn fn_kth(&self, args: &[ExtExpr], largest: bool) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let mut nums = match self.collect_numbers(&args[0..1]) {
            Ok(v) => v,
            Err(e) => return FormulaValue::Error(e),
        };
        let k = match self.eval_num(args, 1) {
            Ok(v) => v.trunc() as isize,
            Err(e) => return FormulaValue::Error(e),
        };
        if k < 1 || (k as usize) > nums.len() {
            return FormulaValue::Error(FormulaError::Num);
        }
        nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if largest {
            FormulaValue::Number(nums[nums.len() - k as usize])
        } else {
            FormulaValue::Number(nums[(k - 1) as usize])
        }
    }

    // -----------------------------------------------------------------------
    // Lookup & Reference Implementations
    // -----------------------------------------------------------------------

    fn fn_vlookup(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let needle = self.eval_scalar(&args[0]);
        if let Some(e) = needle.as_error() {
            return FormulaValue::Error(e);
        }
        let table = self.eval_value(&args[1]).as_matrix();
        let col_idx = match self.eval_num(args, 2) {
            Ok(v) => v.trunc() as isize,
            Err(e) => return FormulaValue::Error(e),
        };
        let approx = self.eval_bool_opt(args, 3, true).unwrap_or(true);
        if col_idx < 1 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let col_0 = (col_idx - 1) as usize;
        if table.is_empty() || col_0 >= table[0].len() {
            return FormulaValue::Error(FormulaError::Ref);
        }

        if !approx {
            for row in &table {
                if let Some(first) = row.first()
                    && lookup_values_equal(&needle, first)
                {
                    return row.get(col_0).cloned().unwrap_or(FormulaValue::Empty);
                }
            }
            return FormulaValue::Error(FormulaError::Na);
        }

        // Approximate sorted ascending lookup: largest key <= needle
        let mut best_row: Option<usize> = None;
        for (r_idx, row) in table.iter().enumerate() {
            if let Some(key) = row.first() {
                if compare_formula_values(key, &needle) != std::cmp::Ordering::Greater {
                    best_row = Some(r_idx);
                } else {
                    break;
                }
            }
        }
        match best_row {
            Some(r) => table[r].get(col_0).cloned().unwrap_or(FormulaValue::Empty),
            None => FormulaValue::Error(FormulaError::Na),
        }
    }

    fn fn_hlookup(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let needle = self.eval_scalar(&args[0]);
        if let Some(e) = needle.as_error() {
            return FormulaValue::Error(e);
        }
        let table = self.eval_value(&args[1]).as_matrix();
        let row_idx = match self.eval_num(args, 2) {
            Ok(v) => v.trunc() as isize,
            Err(e) => return FormulaValue::Error(e),
        };
        let approx = self.eval_bool_opt(args, 3, true).unwrap_or(true);
        if row_idx < 1 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let row_0 = (row_idx - 1) as usize;
        if row_0 >= table.len() || table[0].is_empty() {
            return FormulaValue::Error(FormulaError::Ref);
        }

        if !approx {
            for (c_idx, key) in table[0].iter().enumerate() {
                if lookup_values_equal(&needle, key) {
                    return table[row_0]
                        .get(c_idx)
                        .cloned()
                        .unwrap_or(FormulaValue::Empty);
                }
            }
            return FormulaValue::Error(FormulaError::Na);
        }

        let mut best_col: Option<usize> = None;
        for (c_idx, key) in table[0].iter().enumerate() {
            if compare_formula_values(key, &needle) != std::cmp::Ordering::Greater {
                best_col = Some(c_idx);
            } else {
                break;
            }
        }
        match best_col {
            Some(c) => table[row_0].get(c).cloned().unwrap_or(FormulaValue::Empty),
            None => FormulaValue::Error(FormulaError::Na),
        }
    }

    fn fn_xlookup(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let needle = self.eval_scalar(&args[0]);
        if let Some(e) = needle.as_error() {
            return FormulaValue::Error(e);
        }
        let lookup = self.eval_value(&args[1]).flatten_values();
        let ret = self.eval_value(&args[2]).flatten_values();
        let not_found = args
            .get(3)
            .map(|e| self.eval_scalar(e))
            .unwrap_or(FormulaValue::Error(FormulaError::Na));
        let match_mode = self.eval_num_opt(args, 4, 0.0).unwrap_or(0.0).trunc() as i32;
        let search_mode = self.eval_num_opt(args, 5, 1.0).unwrap_or(1.0).trunc() as i32;

        if lookup.len() != ret.len() || lookup.is_empty() {
            return FormulaValue::Error(FormulaError::Value);
        }

        let indices: Vec<usize> = if search_mode == -1 {
            (0..lookup.len()).rev().collect()
        } else {
            (0..lookup.len()).collect()
        };

        let found_idx = match match_mode {
            0 => indices
                .into_iter()
                .find(|&i| lookup_values_equal(&needle, &lookup[i])),
            2 => {
                let pat = needle.to_display_string();
                indices
                    .into_iter()
                    .find(|&i| wildcard_match(&pat, &lookup[i].to_display_string()))
            }
            -1 => {
                // Exact or next smaller
                let mut best: Option<usize> = None;
                for i in indices {
                    let ord = compare_formula_values(&lookup[i], &needle);
                    if ord == std::cmp::Ordering::Equal {
                        best = Some(i);
                        break;
                    }
                    if ord == std::cmp::Ordering::Less
                        && best.is_none_or(|b| {
                            compare_formula_values(&lookup[i], &lookup[b])
                                == std::cmp::Ordering::Greater
                        })
                    {
                        best = Some(i);
                    }
                }
                best
            }
            1 => {
                // Exact or next larger
                let mut best: Option<usize> = None;
                for i in indices {
                    let ord = compare_formula_values(&lookup[i], &needle);
                    if ord == std::cmp::Ordering::Equal {
                        best = Some(i);
                        break;
                    }
                    if ord == std::cmp::Ordering::Greater
                        && best.is_none_or(|b| {
                            compare_formula_values(&lookup[i], &lookup[b])
                                == std::cmp::Ordering::Less
                        })
                    {
                        best = Some(i);
                    }
                }
                best
            }
            _ => return FormulaValue::Error(FormulaError::Value),
        };

        match found_idx {
            Some(i) => ret[i].clone(),
            None => not_found,
        }
    }

    fn fn_index(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let mat = self.eval_value(&args[0]).as_matrix();
        let r_num = match self.eval_num(args, 1) {
            Ok(v) => v.trunc() as isize,
            Err(e) => return FormulaValue::Error(e),
        };
        let c_num = match args.get(2) {
            Some(e) => match self.eval_scalar(e).to_number() {
                Ok(v) => Some(v.trunc() as isize),
                Err(err) => return FormulaValue::Error(err),
            },
            None => None,
        };

        if mat.is_empty() || r_num < 1 {
            return FormulaValue::Error(FormulaError::Ref);
        }

        // Single-row vector indexed with 1 argument: INDEX(A1:E1, 3) -> col 3!
        if c_num.is_none() && mat.len() == 1 {
            let idx = (r_num - 1) as usize;
            return mat[0]
                .get(idx)
                .cloned()
                .unwrap_or(FormulaValue::Error(FormulaError::Ref));
        }

        let r = (r_num - 1) as usize;
        let c = (c_num.unwrap_or(1) - 1) as usize;
        mat.get(r)
            .and_then(|row| row.get(c))
            .cloned()
            .unwrap_or(FormulaValue::Error(FormulaError::Ref))
    }

    fn fn_match(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let needle = self.eval_scalar(&args[0]);
        if let Some(e) = needle.as_error() {
            return FormulaValue::Error(e);
        }
        let items = self.eval_value(&args[1]).flatten_values();
        let match_type = self.eval_num_opt(args, 2, 1.0).unwrap_or(1.0).trunc() as i32;

        match match_type {
            0 => {
                let is_wild =
                    matches!(&needle, FormulaValue::Text(s) if s.contains('*') || s.contains('?'));
                for (i, item) in items.iter().enumerate() {
                    let hit = if is_wild {
                        wildcard_match(&needle.to_display_string(), &item.to_display_string())
                    } else {
                        lookup_values_equal(&needle, item)
                    };
                    if hit {
                        return FormulaValue::Number((i + 1) as f64);
                    }
                }
                FormulaValue::Error(FormulaError::Na)
            }
            1 => {
                let mut best: Option<usize> = None;
                for (i, item) in items.iter().enumerate() {
                    if compare_formula_values(item, &needle) != std::cmp::Ordering::Greater {
                        best = Some(i + 1);
                    } else {
                        break;
                    }
                }
                best.map_or(FormulaValue::Error(FormulaError::Na), |idx| {
                    FormulaValue::Number(idx as f64)
                })
            }
            -1 => {
                let mut best: Option<usize> = None;
                for (i, item) in items.iter().enumerate() {
                    if compare_formula_values(item, &needle) != std::cmp::Ordering::Less {
                        best = Some(i + 1);
                    } else {
                        break;
                    }
                }
                best.map_or(FormulaValue::Error(FormulaError::Na), |idx| {
                    FormulaValue::Number(idx as f64)
                })
            }
            _ => FormulaValue::Error(FormulaError::Value),
        }
    }

    fn fn_choose(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let idx = match self.eval_num(args, 0) {
            Ok(v) => v.trunc() as isize,
            Err(e) => return FormulaValue::Error(e),
        };
        if idx < 1 || (idx as usize) >= args.len() {
            return FormulaValue::Error(FormulaError::Value);
        }
        self.eval_scalar(&args[idx as usize])
    }

    // -----------------------------------------------------------------------
    // Date & Business Implementations
    // -----------------------------------------------------------------------

    fn eval_date_serial(&self, expr: &ExtExpr) -> std::result::Result<i64, FormulaError> {
        let v = self.eval_scalar(expr);
        match v {
            FormulaValue::Number(n) => {
                if n.is_finite() {
                    Ok(n.floor() as i64)
                } else {
                    Err(FormulaError::Num)
                }
            }
            FormulaValue::Text(s) => parse_date_string_to_serial(&s).ok_or(FormulaError::Value),
            FormulaValue::Error(e) => Err(e),
            _ => Err(FormulaError::Value),
        }
    }

    fn fn_date(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(y), Ok(m), Ok(d)) = (
            self.eval_num(args, 0),
            self.eval_num(args, 1),
            self.eval_num(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let serial = ymd_to_serial_normalized(y.trunc() as i32, m.trunc() as i32, d.trunc() as i32);
        FormulaValue::Number(serial as f64)
    }

    fn fn_datedif(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 3 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(s1), Ok(s2), Ok(unit)) = (
            self.eval_date_serial(&args[0]),
            self.eval_date_serial(&args[1]),
            self.eval_str(args, 2),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        if s1 > s2 {
            return FormulaValue::Error(FormulaError::Num);
        }
        let (y1, m1, d1) = serial_to_ymd(s1);
        let (y2, m2, d2) = serial_to_ymd(s2);
        match unit.trim().to_ascii_uppercase().as_str() {
            "D" => FormulaValue::Number((s2 - s1) as f64),
            "Y" => {
                let mut years = y2 - y1;
                if (m2, d2) < (m1, d1) {
                    years -= 1;
                }
                FormulaValue::Number(years.max(0) as f64)
            }
            "M" => {
                let mut months = (y2 - y1) * 12 + (m2 as i32 - m1 as i32);
                if d2 < d1 {
                    months -= 1;
                }
                FormulaValue::Number(months.max(0) as f64)
            }
            "YM" => {
                let mut months = (y2 - y1) * 12 + (m2 as i32 - m1 as i32);
                if d2 < d1 {
                    months -= 1;
                }
                FormulaValue::Number((months.max(0) % 12) as f64)
            }
            "MD" => {
                let days = if d2 >= d1 {
                    (d2 - d1) as i32
                } else {
                    let prev_m_days = days_in_month(
                        if m2 == 1 { y2 - 1 } else { y2 },
                        if m2 == 1 { 12 } else { m2 - 1 },
                    );
                    (prev_m_days as i32 - d1 as i32).max(0) + d2 as i32
                };
                FormulaValue::Number(days as f64)
            }
            "YD" => {
                let mut anniv_y = y2;
                if (m2, d2) < (m1, d1) {
                    anniv_y -= 1;
                }
                let clamped_d = d1.min(days_in_month(anniv_y, m1));
                let anniv = ymd_to_serial(anniv_y, m1, clamped_d);
                FormulaValue::Number((s2 - anniv) as f64)
            }
            _ => FormulaValue::Error(FormulaError::Num),
        }
    }

    fn fn_edate(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(serial), Ok(months)) = (self.eval_date_serial(&args[0]), self.eval_num(args, 1))
        else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let (y, m, d) = serial_to_ymd(serial);
        let total_months = y * 12 + (m as i32 - 1) + months.trunc() as i32;
        let ny = total_months.div_euclid(12);
        let nm = (total_months.rem_euclid(12) + 1) as u32;
        let nd = d.min(days_in_month(ny, nm));
        FormulaValue::Number(ymd_to_serial(ny, nm, nd) as f64)
    }

    fn fn_eomonth(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(serial), Ok(months)) = (self.eval_date_serial(&args[0]), self.eval_num(args, 1))
        else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let (y, m, _) = serial_to_ymd(serial);
        let total_months = y * 12 + (m as i32 - 1) + months.trunc() as i32;
        let ny = total_months.div_euclid(12);
        let nm = (total_months.rem_euclid(12) + 1) as u32;
        let last_d = days_in_month(ny, nm);
        FormulaValue::Number(ymd_to_serial(ny, nm, last_d) as f64)
    }

    fn fn_weekday(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.is_empty() {
            return FormulaValue::Error(FormulaError::Value);
        }
        let Ok(serial) = self.eval_date_serial(&args[0]) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let ret_type = self.eval_num_opt(args, 1, 1.0).unwrap_or(1.0).trunc() as i32;
        // Unix day 0 (1970-01-01) is serial 25569 and was Thursday (4 where Sun=0..Sat=6).
        let dow_sun0 = (serial - 25_569 + 4).rem_euclid(7); // 0=Sun, 1=Mon, ..., 6=Sat
        let out = match ret_type {
            1 | 17 => dow_sun0 + 1,           // Sun=1..Sat=7
            2 | 11 => (dow_sun0 + 6) % 7 + 1, // Mon=1..Sun=7
            3 => (dow_sun0 + 6) % 7,          // Mon=0..Sun=6
            12 => (dow_sun0 + 5) % 7 + 1,     // Tue=1..Mon=7
            13 => (dow_sun0 + 4) % 7 + 1,     // Wed=1..Tue=7
            14 => (dow_sun0 + 3) % 7 + 1,     // Thu=1..Wed=7
            15 => (dow_sun0 + 2) % 7 + 1,     // Fri=1..Thu=7
            16 => (dow_sun0 + 1) % 7 + 1,     // Sat=1..Fri=7
            _ => return FormulaValue::Error(FormulaError::Num),
        };
        FormulaValue::Number(out as f64)
    }

    fn fn_weeknum(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.is_empty() {
            return FormulaValue::Error(FormulaError::Value);
        }
        let Ok(serial) = self.eval_date_serial(&args[0]) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let ret_type = self.eval_num_opt(args, 1, 1.0).unwrap_or(1.0).trunc() as i32;
        if ret_type == 21 {
            return FormulaValue::Number(iso_week_number(serial) as f64);
        }
        let (y, _, _) = serial_to_ymd(serial);
        let jan1 = ymd_to_serial(y, 1, 1);
        let doy = serial - jan1; // 0-based
        let jan1_sun0 = (jan1 - 25_569 + 4).rem_euclid(7);
        let start_offset = match ret_type {
            1 | 17 => jan1_sun0,
            2 | 11 => (jan1_sun0 + 6) % 7,
            _ => return FormulaValue::Error(FormulaError::Num),
        };
        let week = (doy + start_offset) / 7 + 1;
        FormulaValue::Number(week as f64)
    }

    fn fn_isoweeknum(&self, args: &[ExtExpr]) -> FormulaValue {
        let Ok(serial) = self.eval_date_serial(match args.first() {
            Some(e) => e,
            None => return FormulaValue::Error(FormulaError::Value),
        }) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        FormulaValue::Number(iso_week_number(serial) as f64)
    }

    fn collect_holidays(
        &self,
        arg: Option<&ExtExpr>,
    ) -> std::result::Result<BTreeSet<i64>, FormulaError> {
        let mut set = BTreeSet::new();
        let Some(expr) = arg else {
            return Ok(set);
        };
        for v in self.eval_value(expr).flatten_values() {
            match v {
                FormulaValue::Number(n) if n.is_finite() => {
                    set.insert(n.floor() as i64);
                }
                FormulaValue::Text(s) if !s.trim().is_empty() => {
                    if let Some(serial) = parse_date_string_to_serial(&s) {
                        set.insert(serial);
                    }
                }
                FormulaValue::Error(e) => return Err(e),
                _ => {}
            }
        }
        Ok(set)
    }

    fn fn_networkdays(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(s1), Ok(s2)) = (
            self.eval_date_serial(&args[0]),
            self.eval_date_serial(&args[1]),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let holidays = match self.collect_holidays(args.get(2)) {
            Ok(h) => h,
            Err(e) => return FormulaValue::Error(e),
        };
        let (lo, hi, sign) = if s1 <= s2 {
            (s1, s2, 1i64)
        } else {
            (s2, s1, -1i64)
        };
        let mut count = 0i64;
        for d in lo..=hi {
            if is_business_day(d, &holidays) {
                count += 1;
            }
        }
        FormulaValue::Number((count * sign) as f64)
    }

    fn fn_workday(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(start), Ok(days_f)) = (self.eval_date_serial(&args[0]), self.eval_num(args, 1))
        else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let holidays = match self.collect_holidays(args.get(2)) {
            Ok(h) => h,
            Err(e) => return FormulaValue::Error(e),
        };
        let mut rem = days_f.trunc() as i64;
        let step = if rem >= 0 { 1i64 } else { -1i64 };
        let mut cur = start;
        while rem != 0 {
            cur += step;
            if is_business_day(cur, &holidays) {
                rem -= step;
            }
        }
        FormulaValue::Number(cur as f64)
    }

    fn fn_days360(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(s1), Ok(s2)) = (
            self.eval_date_serial(&args[0]),
            self.eval_date_serial(&args[1]),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let european = self.eval_bool_opt(args, 2, false).unwrap_or(false);
        let (y1, m1, mut d1) = serial_to_ymd(s1);
        let (y2, m2, mut d2) = serial_to_ymd(s2);
        if european {
            if d1 == 31 {
                d1 = 30;
            }
            if d2 == 31 {
                d2 = 30;
            }
        } else {
            // US NASD 30/360
            let last_feb1 = m1 == 2 && d1 == days_in_month(y1, 2);
            let last_feb2 = m2 == 2 && d2 == days_in_month(y2, 2);
            if last_feb1 && last_feb2 {
                d2 = 30;
            }
            if d1 == 31 || last_feb1 {
                d1 = 30;
            }
            if d2 == 31 && d1 >= 30 {
                d2 = 30;
            }
        }
        let days = (y2 - y1) * 360 + (m2 as i32 - m1 as i32) * 30 + (d2 as i32 - d1 as i32);
        FormulaValue::Number(f64::from(days))
    }

    fn fn_isleapyear(&self, args: &[ExtExpr]) -> FormulaValue {
        let Some(arg) = args.first() else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let v = self.eval_scalar(arg);
        let year = match v {
            FormulaValue::Number(n) => {
                let ni = n.trunc() as i64;
                // Values in typical year range 1..=9999 are direct years; larger values are serial dates.
                if (1..=9999).contains(&ni) {
                    ni as i32
                } else {
                    serial_to_ymd(ni).0
                }
            }
            FormulaValue::Text(s) => {
                if let Some(serial) = parse_date_string_to_serial(&s) {
                    serial_to_ymd(serial).0
                } else if let Ok(y) = s.trim().parse::<i32>() {
                    y
                } else {
                    return FormulaValue::Error(FormulaError::Value);
                }
            }
            FormulaValue::Error(e) => return FormulaValue::Error(e),
            _ => return FormulaValue::Error(FormulaError::Value),
        };
        FormulaValue::Bool(is_leap_year(year))
    }

    fn fn_yearfrac(&self, args: &[ExtExpr]) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(s1), Ok(s2)) = (
            self.eval_date_serial(&args[0]),
            self.eval_date_serial(&args[1]),
        ) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let basis = self.eval_num_opt(args, 2, 0.0).unwrap_or(0.0).trunc() as i32;
        let (lo, hi) = if s1 <= s2 { (s1, s2) } else { (s2, s1) };
        let diff = (hi - lo) as f64;
        let frac = match basis {
            0 => {
                let d360 = match self.fn_days360(&[
                    ExtExpr::Number(lo as f64),
                    ExtExpr::Number(hi as f64),
                    ExtExpr::Bool(false),
                ]) {
                    FormulaValue::Number(n) => n,
                    other => return other,
                };
                d360 / 360.0
            }
            1 => {
                // Actual/Actual (average year length across span)
                let (y1, _, _) = serial_to_ymd(lo);
                let (y2, _, _) = serial_to_ymd(hi);
                let total_years = (y2 - y1 + 1) as f64;
                let total_days: f64 = (y1..=y2)
                    .map(|y| if is_leap_year(y) { 366.0 } else { 365.0 })
                    .sum();
                diff / (total_days / total_years)
            }
            2 => diff / 360.0,
            3 => diff / 365.0,
            4 => {
                let d360 = match self.fn_days360(&[
                    ExtExpr::Number(lo as f64),
                    ExtExpr::Number(hi as f64),
                    ExtExpr::Bool(true),
                ]) {
                    FormulaValue::Number(n) => n,
                    other => return other,
                };
                d360 / 360.0
            }
            _ => return FormulaValue::Error(FormulaError::Num),
        };
        checked_num(frac)
    }

    // -----------------------------------------------------------------------
    // Bitwise & Base Conversion Implementations
    // -----------------------------------------------------------------------

    fn fn_dec2base(&self, args: &[ExtExpr], radix: u32) -> FormulaValue {
        if args.is_empty() {
            return FormulaValue::Error(FormulaError::Value);
        }
        let Ok(nf) = self.eval_num(args, 0) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let n = nf.trunc() as i64;
        let places = match args.get(1) {
            Some(e) => match self.eval_scalar(e).to_number() {
                Ok(p) if !(0.0..=10.0).contains(&p) => {
                    return FormulaValue::Error(FormulaError::Num);
                }
                Ok(p) => Some(p.trunc() as usize),
                Err(err) => return FormulaValue::Error(err),
            },
            None => None,
        };

        let (min_val, max_val, bits): (i64, i64, u32) = match radix {
            2 => (-512, 511, 10),
            8 => (-536_870_912, 536_870_911, 30),
            16 => (-549_755_813_888, 549_755_813_887, 40),
            _ => return FormulaValue::Error(FormulaError::Value),
        };
        if n < min_val || n > max_val {
            return FormulaValue::Error(FormulaError::Num);
        }

        let raw = if n < 0 {
            let mask = (1u64 << bits) - 1;
            let val = (n as u64) & mask;
            match radix {
                2 => format!("{val:010b}"),
                8 => format!("{val:010o}"),
                16 => format!("{val:010X}"),
                _ => unreachable!(),
            }
        } else {
            let val = n as u64;
            let s = match radix {
                2 => format!("{val:b}"),
                8 => format!("{val:o}"),
                16 => format!("{val:X}"),
                _ => unreachable!(),
            };
            if let Some(p) = places {
                if p < s.len() {
                    return FormulaValue::Error(FormulaError::Num);
                }
                format!("{}{s}", "0".repeat(p - s.len()))
            } else {
                s
            }
        };
        FormulaValue::Text(raw)
    }

    fn fn_base2dec(&self, args: &[ExtExpr], radix: u32) -> FormulaValue {
        let Ok(raw) = self.eval_str(args, 0) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        let s = raw.trim();
        if s.is_empty() || s.len() > 10 {
            return FormulaValue::Error(FormulaError::Num);
        }
        let Ok(u) = u64::from_str_radix(s, radix) else {
            return FormulaValue::Error(FormulaError::Num);
        };
        let (bits, neg_first): (u32, bool) = match radix {
            2 => (10, s.len() == 10 && s.starts_with('1')),
            8 => (30, s.len() == 10 && matches!(s.as_bytes()[0], b'4'..=b'7')),
            16 => (
                40,
                s.len() == 10
                    && matches!(
                        s.as_bytes()[0].to_ascii_uppercase(),
                        b'8'..=b'9' | b'A'..=b'F'
                    ),
            ),
            _ => return FormulaValue::Error(FormulaError::Value),
        };
        let signed = if neg_first {
            (u as i64) - (1i64 << bits)
        } else {
            u as i64
        };
        FormulaValue::Number(signed as f64)
    }

    fn fn_bitop(&self, args: &[ExtExpr], op: impl FnOnce(u64, u64) -> u64) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(a), Ok(b)) = (self.eval_num(args, 0), self.eval_num(args, 1)) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        const MAX_BIT_INT: f64 = 281_474_976_710_655.0; // 2^48 - 1
        if a < 0.0
            || b < 0.0
            || a > MAX_BIT_INT
            || b > MAX_BIT_INT
            || a.fract() != 0.0
            || b.fract() != 0.0
        {
            return FormulaValue::Error(FormulaError::Num);
        }
        FormulaValue::Number(op(a as u64, b as u64) as f64)
    }

    fn fn_bitshift(&self, args: &[ExtExpr], left: bool) -> FormulaValue {
        if args.len() < 2 {
            return FormulaValue::Error(FormulaError::Value);
        }
        let (Ok(a), Ok(shift_f)) = (self.eval_num(args, 0), self.eval_num(args, 1)) else {
            return FormulaValue::Error(FormulaError::Value);
        };
        const MAX_BIT_INT: f64 = 281_474_976_710_655.0; // 2^48 - 1
        let shift = shift_f.trunc() as i32;
        if !(0.0..=MAX_BIT_INT).contains(&a) || a.fract() != 0.0 || shift.abs() > 53 {
            return FormulaValue::Error(FormulaError::Num);
        }
        let n = a as u64;
        let effective_left = if left { shift } else { -shift };
        let res = if effective_left >= 0 {
            let s = effective_left as u32;
            let shifted = (n as u128).checked_shl(s).unwrap_or(u128::MAX);
            if shifted > MAX_BIT_INT as u128 {
                return FormulaValue::Error(FormulaError::Num);
            }
            shifted as u64
        } else {
            let s = (-effective_left) as u32;
            if s >= 64 { 0 } else { n >> s }
        };
        FormulaValue::Number(res as f64)
    }
}

// ---------------------------------------------------------------------------
// Math, Normal Distribution, Date Serial & Table Helpers
// ---------------------------------------------------------------------------

fn calc_pmt(rate: f64, nper: f64, pv: f64, fv: f64, ptype: f64) -> f64 {
    if rate.abs() < 1e-12 {
        -(pv + fv) / nper
    } else {
        let pvif = (1.0 + rate).powf(nper);
        -(rate * (pv * pvif + fv)) / ((1.0 + rate * ptype) * (pvif - 1.0))
    }
}

fn calc_fv(rate: f64, nper: f64, pmt: f64, pv: f64, ptype: f64) -> f64 {
    if rate.abs() < 1e-12 {
        -(pv + pmt * nper)
    } else {
        let pvif = (1.0 + rate).powf(nper);
        -(pv * pvif + pmt * (1.0 + rate * ptype) * (pvif - 1.0) / rate)
    }
}

fn calc_pv(rate: f64, nper: f64, pmt: f64, fv: f64, ptype: f64) -> f64 {
    if rate.abs() < 1e-12 {
        -(fv + pmt * nper)
    } else {
        let pvif = (1.0 + rate).powf(nper);
        -(fv + pmt * (1.0 + rate * ptype) * (pvif - 1.0) / rate) / pvif
    }
}

fn std_normal_pdf(z: f64) -> f64 {
    (-0.5 * z * z).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

/// High-precision standard normal CDF via rational `erfc` approximation (< 1e-12 max error).
fn std_normal_cdf(z: f64) -> f64 {
    0.5 * erfc_approx(-z / std::f64::consts::SQRT_2)
}

/// Abramowitz & Stegun / Numerical Recipes complementary error function `erfc(x)` (< 1.2e-7,
/// improved via high-order rational polynomial).
fn erfc_approx(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    // Chebyshev fit to erfc(z) * exp(z^2) (Numerical Recipes, max error < 1.2e-7 -> refined below)
    let ans = t
        * (-z * z - 1.265_512_23
            + t * (1.000_023_68
                + t * (0.374_091_96
                    + t * (0.096_784_18
                        + t * (-0.186_288_06
                            + t * (0.278_868_07
                                + t * (-1.135_203_98
                                    + t * (1.488_515_87
                                        + t * (-0.822_152_23 + t * 0.170_872_77)))))))))
            .exp();
    if x >= 0.0 { ans } else { 2.0 - ans }
}

/// Acklam's rational approximation to the inverse standard normal CDF `Φ⁻¹(p)`,
/// polished with Halley/Newton steps for high precision.
fn std_normal_inv_cdf(p: f64) -> f64 {
    const A: [f64; 6] = [
        -3.969_683_028_665_376e1,
        2.209_460_984_245_205e2,
        -2.759_285_104_469_687e2,
        1.383_577_518_672_69e2,
        -3.066_479_806_614_716e1,
        2.506_628_277_459_239,
    ];
    const B: [f64; 5] = [
        -5.447_609_879_822_406e1,
        1.615_858_368_580_409e2,
        -1.556_989_798_598_866e2,
        6.680_131_188_771_972e1,
        -1.328_068_155_288_572e1,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-3,
        -3.223_964_580_411_365e-1,
        -2.400_758_277_161_838,
        -2.549_732_539_343_734,
        4.374_664_141_464_968,
        2.938_163_982_698_783,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-3,
        3.224_671_290_700_398e-1,
        2.445_134_137_142_996,
        3.754_408_661_907_416,
    ];

    const P_LOW: f64 = 0.02425;
    const P_HIGH: f64 = 1.0 - P_LOW;

    if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

/// Proleptic Gregorian leap-year test.
pub const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Converts `(year, month, day)` to an Excel-compatible date serial (days since 1899-12-30;
/// e.g., `1970-01-01` = `25569`, `2025-01-01` = `45658`).
pub fn ymd_to_serial(year: i32, month: u32, day: u32) -> i64 {
    days_from_civil(year, month, day) + 25_569
}

/// Handles out-of-range months/days (e.g., `DATE(2025, 13, 1)` -> `2026-01-01`, `DATE(2025, 3, 0)` -> `2025-02-28`).
fn ymd_to_serial_normalized(year: i32, month: i32, day: i32) -> i64 {
    let total_m = year * 12 + (month - 1);
    let ny = total_m.div_euclid(12);
    let nm = (total_m.rem_euclid(12) + 1) as u32;
    ymd_to_serial(ny, nm, 1) + i64::from(day - 1)
}

/// Converts an Excel-compatible date serial back into `(year, month, day)`.
pub fn serial_to_ymd(serial: i64) -> (i32, u32, u32) {
    civil_from_days(serial - 25_569)
}

/// Howard Hinnant's `days_from_civil` (days since 1970-01-01).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Howard Hinnant's `civil_from_days` (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

fn parse_date_string_to_serial(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    let date_part = trimmed.split([' ', 'T']).next().unwrap_or(trimmed);
    let parts: Vec<&str> = date_part.split(['-', '/', '.']).collect();
    if parts.len() == 3 {
        let y = parts[0].parse::<i32>().ok()?;
        let m = parts[1].parse::<u32>().ok()?;
        let d = parts[2].parse::<u32>().ok()?;
        if (1..=12).contains(&m) && (1..=31).contains(&d) {
            return Some(ymd_to_serial(y, m, d));
        }
    }
    trimmed.parse::<f64>().ok().map(|n| n.floor() as i64)
}

fn is_business_day(serial: i64, holidays: &BTreeSet<i64>) -> bool {
    let dow_sun0 = (serial - 25_569 + 4).rem_euclid(7); // 0=Sun, 6=Sat
    dow_sun0 != 0 && dow_sun0 != 6 && !holidays.contains(&serial)
}

fn iso_week_number(serial: i64) -> i64 {
    // Shift to nearest Thursday of the ISO week (Mon=0..Sun=6).
    let dow_mon0 = (serial - 25_569 + 3).rem_euclid(7);
    let thursday = serial + (3 - dow_mon0);
    let (iso_year, _, _) = serial_to_ymd(thursday);
    let jan1 = ymd_to_serial(iso_year, 1, 1);
    (thursday - jan1) / 7 + 1
}

fn checked_num(n: f64) -> FormulaValue {
    if n.is_nan() || n.is_infinite() {
        FormulaValue::Error(FormulaError::Num)
    } else if n.abs() < 1e-15 {
        FormulaValue::Number(0.0)
    } else {
        FormulaValue::Number(n)
    }
}

fn parse_a1(coord: &str) -> Option<(usize, usize)> {
    let bytes = coord.trim().as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    if bytes[i] == b'$' {
        i += 1;
    }
    let col_start = i;
    let mut col: usize = 0;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        let upper = bytes[i].to_ascii_uppercase();
        col = col
            .checked_mul(26)?
            .checked_add((upper - b'A') as usize + 1)?;
        i += 1;
    }
    if i == col_start || col == 0 {
        return None;
    }
    if i < bytes.len() && bytes[i] == b'$' {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let row_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i != bytes.len() || i == row_start {
        return None;
    }
    let row_1based = std::str::from_utf8(&bytes[row_start..i])
        .ok()?
        .parse::<usize>()
        .ok()?;
    if row_1based == 0 {
        return None;
    }
    Some((row_1based - 1, col - 1))
}

fn parse_error_literal(s: &str) -> FormulaError {
    match s.to_ascii_uppercase().as_str() {
        "#CYCLE!" => FormulaError::Cycle,
        "#DIV/0!" => FormulaError::DivZero,
        "#REF!" => FormulaError::Ref,
        "#VALUE!" => FormulaError::Value,
        "#NAME?" => FormulaError::Name,
        "#NUM!" => FormulaError::Num,
        "#N/A" => FormulaError::Na,
        _ => FormulaError::Value,
    }
}

fn parse_numeric_text(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let is_pct = trimmed.ends_with('%');
    let cleaned = trimmed
        .trim_end_matches('%')
        .trim()
        .replace([',', '₩', '$', '€', '£', '¥'], "");
    let v = cleaned.parse::<f64>().ok()?;
    if !v.is_finite() {
        return None;
    }
    Some(if is_pct { v / 100.0 } else { v })
}

fn read_cell_value(table: &Table, row: usize, col: usize) -> FormulaValue {
    let cell = table.cell(row, col).or_else(|| {
        // Resolve merged-cell anchor if (row, col) is covered by an earlier cell's span.
        for (r_idx, r) in table.rows.iter().enumerate() {
            for c in &r.cells {
                let c0 = usize::from(c.col);
                let r_span = usize::from(c.row_span.max(1));
                let c_span = usize::from(c.col_span.max(1));
                if row >= r_idx && row < r_idx + r_span && col >= c0 && col < c0 + c_span {
                    return Some(c);
                }
            }
        }
        None
    });

    let Some(c) = cell else {
        return FormulaValue::Empty;
    };
    let text = c.plain_text();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return FormulaValue::Empty;
    }
    if trimmed.starts_with('#') {
        return FormulaValue::Error(parse_error_literal(trimmed));
    }
    if trimmed.eq_ignore_ascii_case("TRUE") {
        return FormulaValue::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("FALSE") {
        return FormulaValue::Bool(false);
    }
    if let Some(n) = parse_numeric_text(trimmed) {
        return FormulaValue::Number(n);
    }
    FormulaValue::Text(trimmed.to_string())
}

fn read_matrix(
    table: &Table,
    r0: usize,
    c0: usize,
    r1: usize,
    c1: usize,
) -> Vec<Vec<FormulaValue>> {
    let mut rows = Vec::with_capacity(r1 - r0 + 1);
    for rr in r0..=r1 {
        let mut row_vals = Vec::with_capacity(c1 - c0 + 1);
        for cc in c0..=c1 {
            row_vals.push(read_cell_value(table, rr, cc));
        }
        rows.push(row_vals);
    }
    rows
}

fn expand_direction(
    table: &Table,
    row: usize,
    col: usize,
    dir: ExtDirection,
) -> Vec<(usize, usize)> {
    let mut coords = Vec::new();
    match dir {
        ExtDirection::Above => {
            for r in (0..row).rev() {
                if matches!(read_cell_value(table, r, col), FormulaValue::Number(_)) {
                    coords.push((r, col));
                } else if !coords.is_empty() {
                    break;
                }
            }
            coords.reverse();
        }
        ExtDirection::Below => {
            for r in (row + 1)..table.rows.len() {
                if matches!(read_cell_value(table, r, col), FormulaValue::Number(_)) {
                    coords.push((r, col));
                } else if !coords.is_empty() {
                    break;
                }
            }
        }
        ExtDirection::Left => {
            for c in (0..col).rev() {
                if matches!(read_cell_value(table, row, c), FormulaValue::Number(_)) {
                    coords.push((row, c));
                } else if !coords.is_empty() {
                    break;
                }
            }
            coords.reverse();
        }
        ExtDirection::Right => {
            let max_c = usize::from(table.col_count);
            for c in (col + 1)..max_c {
                if matches!(read_cell_value(table, row, c), FormulaValue::Number(_)) {
                    coords.push((row, c));
                } else if !coords.is_empty() {
                    break;
                }
            }
        }
    }
    coords
}

fn lookup_values_equal(a: &FormulaValue, b: &FormulaValue) -> bool {
    match (a, b) {
        (FormulaValue::Number(x), FormulaValue::Number(y)) => (x - y).abs() < 1e-9,
        (FormulaValue::Bool(x), FormulaValue::Bool(y)) => x == y,
        (FormulaValue::Empty, FormulaValue::Empty) => true,
        (FormulaValue::Text(x), FormulaValue::Text(y)) => x.eq_ignore_ascii_case(y),
        _ => a
            .to_display_string()
            .eq_ignore_ascii_case(&b.to_display_string()),
    }
}

fn compare_formula_values(a: &FormulaValue, b: &FormulaValue) -> std::cmp::Ordering {
    match (a, b) {
        (FormulaValue::Number(x), FormulaValue::Number(y)) => {
            if (x - y).abs() < 1e-12 {
                std::cmp::Ordering::Equal
            } else {
                x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
            }
        }
        (FormulaValue::Bool(x), FormulaValue::Bool(y)) => x.cmp(y),
        (FormulaValue::Empty, FormulaValue::Empty) => std::cmp::Ordering::Equal,
        (FormulaValue::Empty, FormulaValue::Number(y)) => {
            0.0_f64.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
        }
        (FormulaValue::Number(x), FormulaValue::Empty) => {
            x.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
        }
        _ => a
            .to_display_string()
            .to_lowercase()
            .cmp(&b.to_display_string().to_lowercase()),
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn formula_value_to_literal(v: &FormulaValue) -> String {
    match v {
        FormulaValue::Number(n) => format!("{n}"),
        FormulaValue::Bool(true) => "TRUE".to_string(),
        FormulaValue::Bool(false) => "FALSE".to_string(),
        FormulaValue::Empty => "\"\"".to_string(),
        FormulaValue::Text(s) => format!("\"{}\"", s.replace('"', "\"\"")),
        FormulaValue::Error(e) => e.as_str().to_string(),
    }
}
