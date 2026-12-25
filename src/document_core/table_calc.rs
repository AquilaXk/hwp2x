//! Clean-room Table Formula Engine (`table_calc`).
//!
//! Features:
//! - Recursive-descent parser & evaluator with full operator precedence:
//!   comparisons (`= == != <> < <= > >=`), string concatenation (`&`),
//!   arithmetic (`+ - * / % ^`), unary `+ -`, and postfix percentage (`%`).
//! - Cell references (`A1`, `$A$1`, `R1C1`, `R[1]C[-1]`), ranges (`A1:D10`, reversed `D10:A1`),
//!   merged-cell anchor resolution, and directional keywords (`ABOVE`, `BELOW`, `LEFT`, `RIGHT`).
//! - 60+ spreadsheet/Hancom functions across Aggregate/Stats, Math/Trig, Logic, String, Date, Info.
//! - Dependency DAG topological evaluation (Kahn's algorithm) with deterministic cycle detection
//!   (`#CYCLE!`) and standard error tokens (`#DIV/0!`, `#REF!`, `#VALUE!`, `#NAME?`, `#NUM!`, `#N/A`).

use crate::error::{Hwp2xError, Result};
use crate::model::{Paragraph, Run, Table};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Deterministic clock snapshot used for `TODAY()` and `NOW()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormulaClock {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl Default for FormulaClock {
    fn default() -> Self {
        Self::utc_now()
    }
}

impl FormulaClock {
    pub fn new(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// Computes UTC calendar components from `SystemTime::now()` without external chrono crates
    /// (uses deterministic fallback on `wasm32` targets where `SystemTime::now()` is unavailable).
    pub fn utc_now() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self::new(2025, 1, 1, 0, 0, 0)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let days = (secs / 86_400) as i64;
            let rem = secs % 86_400;
            let hour = (rem / 3600) as u32;
            let minute = ((rem % 3600) / 60) as u32;
            let second = (rem % 60) as u32;
            let (year, month, day) = civil_from_days(days);
            Self {
                year,
                month,
                day,
                hour,
                minute,
                second,
            }
        }
    }

    pub fn date_string(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn datetime_string(self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
#[cfg(not(target_arch = "wasm32"))]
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

/// Standard spreadsheet / table formula error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FormulaError {
    Cycle,
    DivZero,
    Ref,
    Value,
    Name,
    Num,
    Na,
}

impl FormulaError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cycle => "#CYCLE!",
            Self::DivZero => "#DIV/0!",
            Self::Ref => "#REF!",
            Self::Value => "#VALUE!",
            Self::Name => "#NAME?",
            Self::Num => "#NUM!",
            Self::Na => "#N/A",
        }
    }
}

impl std::fmt::Display for FormulaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Dynamic result of evaluating a formula expression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FormulaValue {
    Number(f64),
    Text(String),
    Bool(bool),
    Empty,
    Error(FormulaError),
}

impl FormulaValue {
    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }

    pub fn as_error(&self) -> Option<FormulaError> {
        match self {
            Self::Error(e) => Some(*e),
            _ => None,
        }
    }

    pub fn to_number(&self) -> std::result::Result<f64, FormulaError> {
        match self {
            Self::Number(n) => {
                if n.is_nan() || n.is_infinite() {
                    Err(FormulaError::Num)
                } else {
                    Ok(*n)
                }
            }
            Self::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Self::Empty => Ok(0.0),
            Self::Text(s) => parse_numeric_text(s).ok_or(FormulaError::Value),
            Self::Error(e) => Err(*e),
        }
    }

    pub fn to_bool(&self) -> std::result::Result<bool, FormulaError> {
        match self {
            Self::Bool(b) => Ok(*b),
            Self::Number(n) => Ok(n.abs() > 1e-12),
            Self::Empty => Ok(false),
            Self::Text(s) => match s.trim().to_ascii_uppercase().as_str() {
                "TRUE" => Ok(true),
                "FALSE" | "" => Ok(false),
                _ => parse_numeric_text(s)
                    .map(|n| n.abs() > 1e-12)
                    .ok_or(FormulaError::Value),
            },
            Self::Error(e) => Err(*e),
        }
    }

    pub fn to_display_string(&self) -> String {
        match self {
            Self::Number(n) => format_number(*n),
            Self::Text(s) => s.clone(),
            Self::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
            Self::Empty => String::new(),
            Self::Error(e) => e.as_str().to_string(),
        }
    }
}

/// Report returned by [`recalculate_table_report`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecalcReport {
    pub evaluated_cells: usize,
    pub cycle_cells: Vec<(usize, usize)>,
    pub error_cells: Vec<(usize, usize, FormulaError)>,
}

/// Evaluate all cell formulas inside a table in dependency DAG topological order
/// with explicit cycle detection (`#CYCLE!`), updating displayed cell text.
pub fn recalculate_table(table: &mut Table) -> Result<usize> {
    let report = recalculate_table_with_clock(table, FormulaClock::default())?;
    Ok(report.evaluated_cells)
}

/// Evaluate all cell formulas and return a detailed [`RecalcReport`].
pub fn recalculate_table_report(table: &mut Table) -> Result<RecalcReport> {
    recalculate_table_with_clock(table, FormulaClock::default())
}

/// Evaluate all cell formulas using an injected [`FormulaClock`] for deterministic `TODAY`/`NOW`.
pub fn recalculate_table_with_clock(
    table: &mut Table,
    clock: FormulaClock,
) -> Result<RecalcReport> {
    let mut formula_cells: BTreeMap<(usize, usize), String> = BTreeMap::new();
    for (r_idx, row) in table.rows.iter().enumerate() {
        for cell in &row.cells {
            if let Some(formula) = &cell.formula {
                formula_cells.insert((r_idx, usize::from(cell.col)), formula.clone());
            }
        }
    }

    if formula_cells.is_empty() {
        return Ok(RecalcReport::default());
    }

    // Build dependency graph among formula cells: edge dep -> dependent.
    let mut dependents: BTreeMap<(usize, usize), Vec<(usize, usize)>> = BTreeMap::new();
    let mut in_degree: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for &node in formula_cells.keys() {
        in_degree.insert(node, 0);
        dependents.insert(node, Vec::new());
    }

    let mut self_cycles: BTreeSet<(usize, usize)> = BTreeSet::new();
    for (&node, formula) in &formula_cells {
        let deps = extract_formula_dependencies(table, node.0, node.1, formula);
        let mut unique_formula_deps = BTreeSet::new();
        for dep in deps {
            let anchor = resolve_merged_anchor(table, dep.0, dep.1).unwrap_or(dep);
            if anchor == node {
                self_cycles.insert(node);
            } else if formula_cells.contains_key(&anchor) {
                unique_formula_deps.insert(anchor);
            }
        }
        for dep in unique_formula_deps {
            dependents.entry(dep).or_default().push(node);
            *in_degree.entry(node).or_insert(0) += 1;
        }
    }

    // Force self-referential nodes to have positive in-degree so Kahn's flags them as cycle.
    for &sc in &self_cycles {
        *in_degree.entry(sc).or_insert(0) += 1;
    }

    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    for (&node, &deg) in &in_degree {
        if deg == 0 {
            queue.push_back(node);
        }
    }

    let mut topo_order: Vec<(usize, usize)> = Vec::with_capacity(formula_cells.len());
    while let Some(u) = queue.pop_front() {
        topo_order.push(u);
        if let Some(nexts) = dependents.get(&u) {
            for &v in nexts {
                if let Some(deg) = in_degree.get_mut(&v) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        queue.push_back(v);
                    }
                }
            }
        }
    }

    let visited: BTreeSet<(usize, usize)> = topo_order.iter().copied().collect();
    let mut report = RecalcReport::default();

    // Evaluate acyclic cells in topological order so downstream formulas see fresh values.
    for (r, c) in topo_order {
        if let Some(formula) = formula_cells.get(&(r, c)) {
            let original_text = table.cell(r, c).map(|cell| cell.plain_text());
            let val = eval_cell_formula_value_with_clock(table, r, c, formula, clock);
            if let Some(err) = val.as_error() {
                report.error_cells.push((r, c, err));
            }
            let formatted = format_value_preserving_style(&val, original_text.as_deref());
            set_cell_display_text(table, r, c, formatted);
            report.evaluated_cells += 1;
        }
    }

    // Any remaining unvisited formula cell is in a cycle or depends transitively on a cycle.
    for &node in formula_cells.keys() {
        if !visited.contains(&node) {
            report.cycle_cells.push(node);
            report
                .error_cells
                .push((node.0, node.1, FormulaError::Cycle));
            set_cell_display_text(
                table,
                node.0,
                node.1,
                FormulaError::Cycle.as_str().to_string(),
            );
            report.evaluated_cells += 1;
        }
    }

    Ok(report)
}

fn set_cell_display_text(table: &mut Table, row: usize, col: usize, text: String) {
    if let Some(cell) = table.cell_mut(row, col) {
        if let Some(first_p) = cell.paragraphs.first_mut() {
            let cs = first_p.runs.first().map(|r| r.char_shape_id).unwrap_or(0);
            first_p.runs.clear();
            first_p.runs.push(Run::text(cs, text));
        } else {
            cell.paragraphs.push(Paragraph::from_text(text));
        }
    }
}

/// Evaluate a Hancom/spreadsheet table formula returning an `f64` (backward-compatible entry point).
pub fn eval_cell_formula(table: &Table, row: usize, col: usize, formula: &str) -> Result<f64> {
    let val = eval_cell_formula_value(table, row, col, formula);
    match val {
        FormulaValue::Number(n) => {
            if n.is_infinite() || n.is_nan() {
                Ok(0.0)
            } else {
                Ok(n)
            }
        }
        FormulaValue::Bool(b) => Ok(if b { 1.0 } else { 0.0 }),
        FormulaValue::Empty => Ok(0.0),
        FormulaValue::Text(s) => parse_numeric_text(&s)
            .ok_or_else(|| Hwp2xError::Formula(format!("Non-numeric formula result: {s}"))),
        FormulaValue::Error(e) => Err(Hwp2xError::Formula(e.as_str().to_string())),
    }
}

/// Evaluate a table formula returning a full typed [`FormulaValue`] (number, text, bool, empty, or error).
pub fn eval_cell_formula_value(
    table: &Table,
    row: usize,
    col: usize,
    formula: &str,
) -> FormulaValue {
    eval_cell_formula_value_with_clock(table, row, col, formula, FormulaClock::default())
}

/// Evaluate a table formula using an explicit [`FormulaClock`].
pub fn eval_cell_formula_value_with_clock(
    table: &Table,
    row: usize,
    col: usize,
    formula: &str,
    clock: FormulaClock,
) -> FormulaValue {
    let expr_str = formula.trim().trim_start_matches('=').trim();
    if expr_str.is_empty() {
        return FormulaValue::Empty;
    }
    let tokens = match tokenize(expr_str) {
        Ok(t) => t,
        Err(e) => return FormulaValue::Error(e),
    };
    let mut parser = Parser::new(&tokens);
    let ast = match parser.parse_expr() {
        Ok(a) => a,
        Err(e) => return FormulaValue::Error(e),
    };
    if !parser.is_at_end() {
        return FormulaValue::Error(FormulaError::Value);
    }
    let ctx = EvalContext {
        table,
        row,
        col,
        clock,
    };
    ctx.eval(&ast)
}

/// Extract all referenced cell coordinates `(row, col)` from a formula (expanding ranges & directional keywords).
pub fn extract_formula_dependencies(
    table: &Table,
    row: usize,
    col: usize,
    formula: &str,
) -> Vec<(usize, usize)> {
    let expr_str = formula.trim().trim_start_matches('=').trim();
    if expr_str.is_empty() {
        return Vec::new();
    }
    let Ok(tokens) = tokenize(expr_str) else {
        return Vec::new();
    };
    let mut parser = Parser::new(&tokens);
    let Ok(ast) = parser.parse_expr() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_ast_deps(table, row, col, &ast, &mut out);
    out
}

fn collect_ast_deps(
    table: &Table,
    row: usize,
    col: usize,
    expr: &Expr,
    out: &mut Vec<(usize, usize)>,
) {
    match expr {
        Expr::Number(_) | Expr::Text(_) | Expr::Bool(_) | Expr::Error(_) => {}
        Expr::CellRef(r) => {
            if let Ok(coord) = r.resolve(row, col) {
                out.push(coord);
            }
        }
        Expr::Range(a, b) => {
            if let (Ok(c1), Ok(c2)) = (a.resolve(row, col), b.resolve(row, col)) {
                let r0 = c1.0.min(c2.0);
                let r1 = c1.0.max(c2.0);
                let col0 = c1.1.min(c2.1);
                let col1 = c1.1.max(c2.1);
                for rr in r0..=r1 {
                    for cc in col0..=col1 {
                        out.push((rr, cc));
                    }
                }
            }
        }
        Expr::Direction(dir) => {
            for coord in expand_direction(table, row, col, *dir) {
                out.push(coord);
            }
        }
        Expr::Unary(_, inner) | Expr::PostfixPercent(inner) => {
            collect_ast_deps(table, row, col, inner, out);
        }
        Expr::Binary(_, lhs, rhs) => {
            collect_ast_deps(table, row, col, lhs, out);
            collect_ast_deps(table, row, col, rhs, out);
        }
        Expr::Call(_, args) => {
            for a in args {
                collect_ast_deps(table, row, col, a, out);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Text(String),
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
}

fn tokenize(input: &str) -> std::result::Result<Vec<Token>, FormulaError> {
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
                tokens.push(Token::Plus);
                i += 1;
            }
            '-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            '*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            '/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            '%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            '^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            '&' => {
                tokens.push(Token::Amp);
                i += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            ':' => {
                tokens.push(Token::Colon);
                i += 1;
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    i += 2;
                } else {
                    i += 1;
                }
                tokens.push(Token::Eq);
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Neq);
                    i += 2;
                } else {
                    return Err(FormulaError::Value);
                }
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Le);
                    i += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '>' {
                    tokens.push(Token::Neq);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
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
                tokens.push(Token::Text(s));
            }
            '#' => {
                // Error literal like #N/A, #DIV/0!, #REF!, #VALUE!, #NAME?, #NUM!, #CYCLE!
                let start = i;
                i += 1;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '/' | '!' | '?' | '_'))
                {
                    i += 1;
                }
                let lit: String = chars[start..i].iter().collect();
                tokens.push(Token::Ident(lit));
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
                tokens.push(Token::Number(n));
            }
            c if c.is_ascii_alphabetic() || c == '$' || c == '_' => {
                // Handles identifiers, $A$1, and R1C1 / R[1]C[-1] references.
                let start = i;
                while i < chars.len() {
                    let cur = chars[i];
                    if cur.is_ascii_alphanumeric() || cur == '_' || cur == '$' {
                        i += 1;
                    } else if cur == '[' {
                        // Allow R[+1]C[-2] bracket offsets inside R1C1 references.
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
                tokens.push(Token::Ident(ident));
            }
            _ => return Err(FormulaError::Value),
        }
    }

    Ok(tokens)
}

// ---------------------------------------------------------------------------
// AST & Recursive-Descent Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Above,
    Below,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellRef {
    Absolute {
        row: usize,
        col: usize,
    },
    R1C1 {
        row_rel: bool,
        row: isize,
        col_rel: bool,
        col: isize,
    },
}

impl CellRef {
    fn resolve(
        self,
        cur_row: usize,
        cur_col: usize,
    ) -> std::result::Result<(usize, usize), FormulaError> {
        match self {
            Self::Absolute { row, col } => Ok((row, col)),
            Self::R1C1 {
                row_rel,
                row,
                col_rel,
                col,
            } => {
                let r = if row_rel {
                    (cur_row as isize) + row
                } else {
                    row
                };
                let c = if col_rel {
                    (cur_col as isize) + col
                } else {
                    col
                };
                if r < 0 || c < 0 {
                    Err(FormulaError::Ref)
                } else {
                    Ok((r as usize, c as usize))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnaryOp {
    Plus,
    Minus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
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
enum Expr {
    Number(f64),
    Text(String),
    Bool(bool),
    Error(FormulaError),
    CellRef(CellRef),
    Range(CellRef, CellRef),
    Direction(Direction),
    Unary(UnaryOp, Box<Expr>),
    PostfixPercent(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Self { tokens, pos: 0 }
    }

    fn is_at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_next(&self) -> Option<&Token> {
        self.tokens.get(self.pos + 1)
    }

    fn advance(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_expr(&mut self) -> std::result::Result<Expr, FormulaError> {
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> std::result::Result<Expr, FormulaError> {
        let mut left = self.parse_concat()?;
        loop {
            let op = match self.peek() {
                Some(Token::Eq) => BinOp::Eq,
                Some(Token::Neq) => BinOp::Neq,
                Some(Token::Lt) => BinOp::Lt,
                Some(Token::Le) => BinOp::Le,
                Some(Token::Gt) => BinOp::Gt,
                Some(Token::Ge) => BinOp::Ge,
                _ => break,
            };
            self.advance();
            let right = self.parse_concat()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> std::result::Result<Expr, FormulaError> {
        let mut left = self.parse_add_sub()?;
        while matches!(self.peek(), Some(Token::Amp)) {
            self.advance();
            let right = self.parse_add_sub()?;
            left = Expr::Binary(BinOp::Concat, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_add_sub(&mut self) -> std::result::Result<Expr, FormulaError> {
        let mut left = self.parse_mul_div()?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinOp::Add,
                Some(Token::Minus) => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_mul_div()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_mul_div(&mut self) -> std::result::Result<Expr, FormulaError> {
        let mut left = self.parse_power()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => BinOp::Mul,
                Some(Token::Slash) => BinOp::Div,
                Some(Token::Percent) if starts_unary(self.peek_next()) => BinOp::Mod,
                _ => break,
            };
            self.advance();
            let right = self.parse_power()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_power(&mut self) -> std::result::Result<Expr, FormulaError> {
        let base = self.parse_unary()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.advance();
            let exp = self.parse_power()?; // right-associative
            return Ok(Expr::Binary(BinOp::Pow, Box::new(base), Box::new(exp)));
        }
        Ok(base)
    }

    fn parse_unary(&mut self) -> std::result::Result<Expr, FormulaError> {
        match self.peek() {
            Some(Token::Plus) => {
                self.advance();
                let inner = self.parse_unary()?;
                Ok(Expr::Unary(UnaryOp::Plus, Box::new(inner)))
            }
            Some(Token::Minus) => {
                self.advance();
                let inner = self.parse_unary()?;
                Ok(Expr::Unary(UnaryOp::Minus, Box::new(inner)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> std::result::Result<Expr, FormulaError> {
        let mut expr = self.parse_primary()?;
        while matches!(self.peek(), Some(Token::Percent)) && !starts_unary(self.peek_next()) {
            self.advance();
            expr = Expr::PostfixPercent(Box::new(expr));
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> std::result::Result<Expr, FormulaError> {
        match self.peek().cloned() {
            Some(Token::Number(n)) => {
                self.advance();
                Ok(Expr::Number(n))
            }
            Some(Token::Text(s)) => {
                self.advance();
                Ok(Expr::Text(s))
            }
            Some(Token::LParen) => {
                self.advance();
                let inner = self.parse_expr()?;
                if matches!(self.peek(), Some(Token::RParen)) {
                    self.advance();
                    Ok(inner)
                } else {
                    Err(FormulaError::Value)
                }
            }
            Some(Token::Ident(ident)) => {
                self.advance();
                // Function invocation
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.advance();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek(), Some(Token::Comma)) {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                    }
                    if matches!(self.peek(), Some(Token::RParen)) {
                        self.advance();
                    } else {
                        return Err(FormulaError::Value);
                    }
                    return Ok(Expr::Call(ident.to_ascii_uppercase(), args));
                }

                // Error literals
                if ident.starts_with('#') {
                    return Ok(Expr::Error(parse_error_literal(&ident)));
                }

                // Keywords
                match ident.to_ascii_uppercase().as_str() {
                    "TRUE" => return Ok(Expr::Bool(true)),
                    "FALSE" => return Ok(Expr::Bool(false)),
                    "ABOVE" => return Ok(Expr::Direction(Direction::Above)),
                    "BELOW" => return Ok(Expr::Direction(Direction::Below)),
                    "LEFT" => return Ok(Expr::Direction(Direction::Left)),
                    "RIGHT" => return Ok(Expr::Direction(Direction::Right)),
                    _ => {}
                }

                // Cell reference or Range (ref1:ref2)
                if let Some(first_ref) = parse_cell_ref(&ident) {
                    if matches!(self.peek(), Some(Token::Colon)) {
                        self.advance();
                        if let Some(Token::Ident(second_ident)) = self.peek().cloned() {
                            self.advance();
                            if let Some(second_ref) = parse_cell_ref(&second_ident) {
                                return Ok(Expr::Range(first_ref, second_ref));
                            }
                        }
                        return Err(FormulaError::Ref);
                    }
                    return Ok(Expr::CellRef(first_ref));
                }

                Err(FormulaError::Name)
            }
            _ => Err(FormulaError::Value),
        }
    }
}

fn starts_unary(tok: Option<&Token>) -> bool {
    matches!(
        tok,
        Some(
            Token::Number(_)
                | Token::Text(_)
                | Token::Ident(_)
                | Token::LParen
                | Token::Plus
                | Token::Minus
        )
    )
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

// ---------------------------------------------------------------------------
// Cell Reference Parsing (`A1`, `$A$1`, `R1C1`, `R[1]C[-1]`)
// ---------------------------------------------------------------------------

fn parse_cell_ref(s: &str) -> Option<CellRef> {
    parse_r1c1(s).or_else(|| parse_a1(s).map(|(row, col)| CellRef::Absolute { row, col }))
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

fn parse_r1c1(coord: &str) -> Option<CellRef> {
    let s = coord.trim();
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < 2 || !chars[0].eq_ignore_ascii_case(&'R') {
        return None;
    }
    let mut i = 1usize;
    let (row_rel, row_val) = if i < chars.len() && chars[i] == '[' {
        i += 1;
        let start = i;
        while i < chars.len() && chars[i] != ']' {
            i += 1;
        }
        if i >= chars.len() {
            return None;
        }
        let num: isize = chars[start..i].iter().collect::<String>().parse().ok()?;
        i += 1; // skip ']'
        (true, num)
    } else if i < chars.len() && chars[i].is_ascii_digit() {
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        let num: isize = chars[start..i].iter().collect::<String>().parse().ok()?;
        if num <= 0 {
            return None;
        }
        (false, num - 1)
    } else {
        (true, 0)
    };

    if i >= chars.len() || !chars[i].eq_ignore_ascii_case(&'C') {
        return None;
    }
    i += 1;

    let (col_rel, col_val) = if i < chars.len() && chars[i] == '[' {
        i += 1;
        let start = i;
        while i < chars.len() && chars[i] != ']' {
            i += 1;
        }
        if i >= chars.len() {
            return None;
        }
        let num: isize = chars[start..i].iter().collect::<String>().parse().ok()?;
        i += 1;
        (true, num)
    } else if i < chars.len() && chars[i].is_ascii_digit() {
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        let num: isize = chars[start..i].iter().collect::<String>().parse().ok()?;
        if num <= 0 {
            return None;
        }
        (false, num - 1)
    } else {
        (true, 0)
    };

    if i != chars.len() {
        return None;
    }

    // Disambiguate from A1 like "R1" (no C) — already checked C presence.
    // Disambiguate pure "RC" with no digits/brackets unless exact "RC".
    Some(CellRef::R1C1 {
        row_rel,
        row: row_val,
        col_rel,
        col: col_val,
    })
}

// ---------------------------------------------------------------------------
// Evaluator & 60+ Functions
// ---------------------------------------------------------------------------

struct EvalContext<'a> {
    table: &'a Table,
    row: usize,
    col: usize,
    clock: FormulaClock,
}

impl<'a> EvalContext<'a> {
    fn eval(&self, expr: &Expr) -> FormulaValue {
        match expr {
            Expr::Number(n) => FormulaValue::Number(*n),
            Expr::Text(s) => FormulaValue::Text(s.clone()),
            Expr::Bool(b) => FormulaValue::Bool(*b),
            Expr::Error(e) => FormulaValue::Error(*e),
            Expr::CellRef(cr) => match cr.resolve(self.row, self.col) {
                Ok((r, c)) => read_cell_value(self.table, r, c),
                Err(e) => FormulaValue::Error(e),
            },
            Expr::Range(_, _) | Expr::Direction(_) => {
                // Range used directly outside aggregate -> #VALUE!
                FormulaValue::Error(FormulaError::Value)
            }
            Expr::Unary(op, inner) => {
                let v = self.eval(inner);
                match v.to_number() {
                    Ok(n) => match op {
                        UnaryOp::Plus => FormulaValue::Number(n),
                        UnaryOp::Minus => FormulaValue::Number(-n),
                    },
                    Err(e) => FormulaValue::Error(e),
                }
            }
            Expr::PostfixPercent(inner) => {
                let v = self.eval(inner);
                match v.to_number() {
                    Ok(n) => FormulaValue::Number(n / 100.0),
                    Err(e) => FormulaValue::Error(e),
                }
            }
            Expr::Binary(op, lhs, rhs) => self.eval_binary(*op, lhs, rhs),
            Expr::Call(name, args) => self.eval_call(name, args),
        }
    }

    fn eval_binary(&self, op: BinOp, lhs: &Expr, rhs: &Expr) -> FormulaValue {
        let l = self.eval(lhs);
        if let Some(e) = l.as_error() {
            return FormulaValue::Error(e);
        }
        let r = self.eval(rhs);
        if let Some(e) = r.as_error() {
            return FormulaValue::Error(e);
        }

        match op {
            BinOp::Concat => FormulaValue::Text(format!(
                "{}{}",
                l.to_display_string(),
                r.to_display_string()
            )),
            BinOp::Eq | BinOp::Neq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let ord = compare_values(&l, &r);
                let b = match op {
                    BinOp::Eq => ord == std::cmp::Ordering::Equal,
                    BinOp::Neq => ord != std::cmp::Ordering::Equal,
                    BinOp::Lt => ord == std::cmp::Ordering::Less,
                    BinOp::Le => ord != std::cmp::Ordering::Greater,
                    BinOp::Gt => ord == std::cmp::Ordering::Greater,
                    BinOp::Ge => ord != std::cmp::Ordering::Less,
                    _ => unreachable!(),
                };
                FormulaValue::Bool(b)
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                let a = match l.to_number() {
                    Ok(n) => n,
                    Err(e) => return FormulaValue::Error(e),
                };
                let b = match r.to_number() {
                    Ok(n) => n,
                    Err(e) => return FormulaValue::Error(e),
                };
                match op {
                    BinOp::Add => checked_num(a + b),
                    BinOp::Sub => checked_num(a - b),
                    BinOp::Mul => checked_num(a * b),
                    BinOp::Div => {
                        if b.abs() < 1e-15 {
                            FormulaValue::Error(FormulaError::DivZero)
                        } else {
                            checked_num(a / b)
                        }
                    }
                    BinOp::Mod => {
                        if b.abs() < 1e-15 {
                            FormulaValue::Error(FormulaError::DivZero)
                        } else {
                            // Spreadsheet MOD sign matches divisor: n - d * floor(n / d)
                            checked_num(a - b * (a / b).floor())
                        }
                    }
                    BinOp::Pow => checked_num(a.powf(b)),
                    _ => unreachable!(),
                }
            }
        }
    }

    fn collect_arg_values(
        &self,
        args: &[Expr],
    ) -> std::result::Result<Vec<FormulaValue>, FormulaError> {
        let mut out = Vec::new();
        for arg in args {
            match arg {
                Expr::Range(a, b) => {
                    let c1 = a.resolve(self.row, self.col)?;
                    let c2 = b.resolve(self.row, self.col)?;
                    let r0 = c1.0.min(c2.0);
                    let r1 = c1.0.max(c2.0);
                    let col0 = c1.1.min(c2.1);
                    let col1 = c1.1.max(c2.1);
                    for rr in r0..=r1 {
                        for cc in col0..=col1 {
                            out.push(read_cell_value(self.table, rr, cc));
                        }
                    }
                }
                Expr::Direction(dir) => {
                    for (rr, cc) in expand_direction(self.table, self.row, self.col, *dir) {
                        out.push(read_cell_value(self.table, rr, cc));
                    }
                }
                _ => out.push(self.eval(arg)),
            }
        }
        Ok(out)
    }

    fn collect_numeric_args(&self, args: &[Expr]) -> std::result::Result<Vec<f64>, FormulaError> {
        let mut nums = Vec::new();
        for arg in args {
            match arg {
                Expr::Range(a, b) => {
                    let c1 = a.resolve(self.row, self.col)?;
                    let c2 = b.resolve(self.row, self.col)?;
                    let r0 = c1.0.min(c2.0);
                    let r1 = c1.0.max(c2.0);
                    let col0 = c1.1.min(c2.1);
                    let col1 = c1.1.max(c2.1);
                    for rr in r0..=r1 {
                        for cc in col0..=col1 {
                            match read_cell_value(self.table, rr, cc) {
                                FormulaValue::Number(n) => nums.push(n),
                                FormulaValue::Error(e) => return Err(e),
                                _ => {}
                            }
                        }
                    }
                }
                Expr::Direction(dir) => {
                    for (rr, cc) in expand_direction(self.table, self.row, self.col, *dir) {
                        match read_cell_value(self.table, rr, cc) {
                            FormulaValue::Number(n) => nums.push(n),
                            FormulaValue::Error(e) => return Err(e),
                            _ => {}
                        }
                    }
                }
                Expr::CellRef(cr) => {
                    let (rr, cc) = cr.resolve(self.row, self.col)?;
                    match read_cell_value(self.table, rr, cc) {
                        FormulaValue::Number(n) => nums.push(n),
                        FormulaValue::Error(e) => return Err(e),
                        _ => {}
                    }
                }
                _ => {
                    let v = self.eval(arg);
                    match v {
                        FormulaValue::Number(n) => nums.push(n),
                        FormulaValue::Bool(b) => nums.push(if b { 1.0 } else { 0.0 }),
                        FormulaValue::Error(e) => return Err(e),
                        FormulaValue::Empty => {}
                        FormulaValue::Text(s) => {
                            if let Some(n) = parse_numeric_text(&s) {
                                nums.push(n);
                            } else {
                                return Err(FormulaError::Value);
                            }
                        }
                    }
                }
            }
        }
        Ok(nums)
    }

    fn eval_num_arg(&self, args: &[Expr], idx: usize) -> std::result::Result<f64, FormulaError> {
        let expr = args.get(idx).ok_or(FormulaError::Value)?;
        self.eval(expr).to_number()
    }

    fn eval_num_arg_opt(
        &self,
        args: &[Expr],
        idx: usize,
        default: f64,
    ) -> std::result::Result<f64, FormulaError> {
        match args.get(idx) {
            Some(e) => self.eval(e).to_number(),
            None => Ok(default),
        }
    }

    fn eval_str_arg(&self, args: &[Expr], idx: usize) -> std::result::Result<String, FormulaError> {
        let expr = args.get(idx).ok_or(FormulaError::Value)?;
        let val = self.eval(expr);
        if let Some(e) = val.as_error() {
            return Err(e);
        }
        Ok(val.to_display_string())
    }

    fn eval_call(&self, func: &str, args: &[Expr]) -> FormulaValue {
        match func {
            // ── Logical & Conditional ──
            "TRUE" => FormulaValue::Bool(true),
            "FALSE" => FormulaValue::Bool(false),
            "PI" => FormulaValue::Number(std::f64::consts::PI),
            "IF" => {
                if args.len() < 2 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let cond = match self.eval(&args[0]).to_bool() {
                    Ok(b) => b,
                    Err(e) => return FormulaValue::Error(e),
                };
                if cond {
                    self.eval(&args[1])
                } else if let Some(else_expr) = args.get(2) {
                    self.eval(else_expr)
                } else {
                    FormulaValue::Bool(false)
                }
            }
            "IFS" => {
                if args.len() < 2 || !args.len().is_multiple_of(2) {
                    return FormulaValue::Error(FormulaError::Value);
                }
                for pair in args.as_chunks::<2>().0 {
                    match self.eval(&pair[0]).to_bool() {
                        Ok(true) => return self.eval(&pair[1]),
                        Ok(false) => continue,
                        Err(e) => return FormulaValue::Error(e),
                    }
                }
                FormulaValue::Error(FormulaError::Na)
            }
            "IFERROR" => {
                if args.len() < 2 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let primary = self.eval(&args[0]);
                if primary.is_error() {
                    self.eval(&args[1])
                } else {
                    primary
                }
            }
            "AND" => {
                let vals = match self.collect_arg_values(args) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if vals.is_empty() {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let mut result = true;
                for v in vals {
                    match v {
                        FormulaValue::Empty => continue,
                        _ => match v.to_bool() {
                            Ok(b) => result &= b,
                            Err(e) => return FormulaValue::Error(e),
                        },
                    }
                }
                FormulaValue::Bool(result)
            }
            "OR" => {
                let vals = match self.collect_arg_values(args) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if vals.is_empty() {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let mut result = false;
                for v in vals {
                    match v {
                        FormulaValue::Empty => continue,
                        _ => match v.to_bool() {
                            Ok(b) => result |= b,
                            Err(e) => return FormulaValue::Error(e),
                        },
                    }
                }
                FormulaValue::Bool(result)
            }
            "XOR" => {
                let vals = match self.collect_arg_values(args) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if vals.is_empty() {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let mut trues = 0usize;
                for v in vals {
                    match v {
                        FormulaValue::Empty => continue,
                        _ => match v.to_bool() {
                            Ok(true) => trues += 1,
                            Ok(false) => {}
                            Err(e) => return FormulaValue::Error(e),
                        },
                    }
                }
                FormulaValue::Bool(trues % 2 == 1)
            }
            "NOT" => {
                let Some(arg) = args.first() else {
                    return FormulaValue::Error(FormulaError::Value);
                };
                match self.eval(arg).to_bool() {
                    Ok(b) => FormulaValue::Bool(!b),
                    Err(e) => FormulaValue::Error(e),
                }
            }

            // ── Info Functions ──
            "ISBLANK" => {
                let Some(arg) = args.first() else {
                    return FormulaValue::Error(FormulaError::Value);
                };
                FormulaValue::Bool(matches!(self.eval(arg), FormulaValue::Empty))
            }
            "ISNUMBER" => {
                let Some(arg) = args.first() else {
                    return FormulaValue::Error(FormulaError::Value);
                };
                FormulaValue::Bool(matches!(self.eval(arg), FormulaValue::Number(_)))
            }
            "ISERROR" => {
                let Some(arg) = args.first() else {
                    return FormulaValue::Error(FormulaError::Value);
                };
                FormulaValue::Bool(self.eval(arg).is_error())
            }

            // ── Aggregate & Statistical ──
            "SUM" => match self.collect_numeric_args(args) {
                Ok(nums) => FormulaValue::Number(nums.iter().sum()),
                Err(e) => FormulaValue::Error(e),
            },
            "AVG" | "AVERAGE" => match self.collect_numeric_args(args) {
                Ok(nums) => {
                    if nums.is_empty() {
                        FormulaValue::Error(FormulaError::DivZero)
                    } else {
                        FormulaValue::Number(nums.iter().sum::<f64>() / nums.len() as f64)
                    }
                }
                Err(e) => FormulaValue::Error(e),
            },
            "COUNT" => match self.collect_numeric_args(args) {
                Ok(nums) => FormulaValue::Number(nums.len() as f64),
                Err(e) => FormulaValue::Error(e),
            },
            "COUNTA" => match self.collect_arg_values(args) {
                Ok(vals) => {
                    let count = vals
                        .iter()
                        .filter(|v| !matches!(v, FormulaValue::Empty))
                        .count();
                    FormulaValue::Number(count as f64)
                }
                Err(e) => FormulaValue::Error(e),
            },
            "COUNTBLANK" => match self.collect_arg_values(args) {
                Ok(vals) => {
                    let count = vals
                        .iter()
                        .filter(|v| {
                            matches!(v, FormulaValue::Empty)
                                || matches!(v, FormulaValue::Text(s) if s.is_empty())
                        })
                        .count();
                    FormulaValue::Number(count as f64)
                }
                Err(e) => FormulaValue::Error(e),
            },
            "MIN" => match self.collect_numeric_args(args) {
                Ok(nums) => {
                    if nums.is_empty() {
                        FormulaValue::Number(0.0)
                    } else {
                        FormulaValue::Number(nums.iter().copied().fold(f64::INFINITY, f64::min))
                    }
                }
                Err(e) => FormulaValue::Error(e),
            },
            "MAX" => match self.collect_numeric_args(args) {
                Ok(nums) => {
                    if nums.is_empty() {
                        FormulaValue::Number(0.0)
                    } else {
                        FormulaValue::Number(nums.iter().copied().fold(f64::NEG_INFINITY, f64::max))
                    }
                }
                Err(e) => FormulaValue::Error(e),
            },
            "PRODUCT" | "PROD" => match self.collect_numeric_args(args) {
                Ok(nums) => {
                    if nums.is_empty() {
                        FormulaValue::Number(0.0)
                    } else {
                        FormulaValue::Number(nums.iter().product())
                    }
                }
                Err(e) => FormulaValue::Error(e),
            },
            "MEDIAN" => match self.collect_numeric_args(args) {
                Ok(mut nums) => {
                    if nums.is_empty() {
                        FormulaValue::Error(FormulaError::Num)
                    } else {
                        nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                        let mid = nums.len() / 2;
                        let med = if nums.len() % 2 == 1 {
                            nums[mid]
                        } else {
                            (nums[mid - 1] + nums[mid]) / 2.0
                        };
                        FormulaValue::Number(med)
                    }
                }
                Err(e) => FormulaValue::Error(e),
            },
            "VAR" | "VAR.S" => match self.collect_numeric_args(args) {
                Ok(nums) => variance(&nums, true),
                Err(e) => FormulaValue::Error(e),
            },
            "VARP" | "VAR.P" => match self.collect_numeric_args(args) {
                Ok(nums) => variance(&nums, false),
                Err(e) => FormulaValue::Error(e),
            },
            "STDEV" | "STDEV.S" => match self.collect_numeric_args(args) {
                Ok(nums) => match variance(&nums, true) {
                    FormulaValue::Number(v) => FormulaValue::Number(v.sqrt()),
                    other => other,
                },
                Err(e) => FormulaValue::Error(e),
            },
            "STDEVP" | "STDEV.P" => match self.collect_numeric_args(args) {
                Ok(nums) => match variance(&nums, false) {
                    FormulaValue::Number(v) => FormulaValue::Number(v.sqrt()),
                    other => other,
                },
                Err(e) => FormulaValue::Error(e),
            },
            "RANK" => {
                if args.len() < 2 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let target = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let nums = match self.collect_numeric_args(&args[1..2]) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let order = match self.eval_num_arg_opt(args, 2, 0.0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let ascending = order.abs() > 1e-12;
                let mut found = false;
                let mut better = 0usize;
                for &n in &nums {
                    if (n - target).abs() <= 1e-12 {
                        found = true;
                    } else if (ascending && n < target) || (!ascending && n > target) {
                        better += 1;
                    }
                }
                if !found {
                    FormulaValue::Error(FormulaError::Na)
                } else {
                    FormulaValue::Number((better + 1) as f64)
                }
            }
            "PERCENT" => {
                let part = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let whole = match self.eval_num_arg(args, 1) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if whole.abs() < 1e-15 {
                    FormulaValue::Error(FormulaError::DivZero)
                } else {
                    checked_num((part / whole) * 100.0)
                }
            }
            "COUNTIF" => {
                if args.len() < 2 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let vals = match self.collect_arg_values(&args[0..1]) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let criteria = self.eval(&args[1]);
                if let Some(e) = criteria.as_error() {
                    return FormulaValue::Error(e);
                }
                let count = vals
                    .iter()
                    .filter(|v| matches_criteria(v, &criteria))
                    .count();
                FormulaValue::Number(count as f64)
            }
            "SUMIF" | "AVERAGEIF" => {
                if args.len() < 2 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let crit_vals = match self.collect_arg_values(&args[0..1]) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let criteria = self.eval(&args[1]);
                if let Some(e) = criteria.as_error() {
                    return FormulaValue::Error(e);
                }
                let target_vals = if args.len() >= 3 {
                    match self.collect_arg_values(&args[2..3]) {
                        Ok(v) => v,
                        Err(e) => return FormulaValue::Error(e),
                    }
                } else {
                    crit_vals.clone()
                };
                let mut sum = 0.0;
                let mut count = 0usize;
                for (cv, tv) in crit_vals.iter().zip(target_vals.iter()) {
                    if matches_criteria(cv, &criteria)
                        && let FormulaValue::Number(n) = tv
                    {
                        sum += *n;
                        count += 1;
                    }
                }
                if func == "AVERAGEIF" {
                    if count == 0 {
                        FormulaValue::Error(FormulaError::DivZero)
                    } else {
                        FormulaValue::Number(sum / count as f64)
                    }
                } else {
                    FormulaValue::Number(sum)
                }
            }

            // ── Math & Rounding ──
            "ROUND" => {
                let x = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let digits = match self.eval_num_arg_opt(args, 1, 0.0) {
                    Ok(v) => v.trunc() as i32,
                    Err(e) => return FormulaValue::Error(e),
                };
                let factor = 10f64.powi(digits);
                checked_num((x * factor).round() / factor)
            }
            "ROUNDUP" => {
                let x = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let digits = match self.eval_num_arg_opt(args, 1, 0.0) {
                    Ok(v) => v.trunc() as i32,
                    Err(e) => return FormulaValue::Error(e),
                };
                let factor = 10f64.powi(digits);
                let scaled = x * factor;
                let rounded = if scaled >= 0.0 {
                    scaled.ceil()
                } else {
                    scaled.floor()
                };
                checked_num(rounded / factor)
            }
            "ROUNDDOWN" | "TRUNC" => {
                let x = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let digits = match self.eval_num_arg_opt(args, 1, 0.0) {
                    Ok(v) => v.trunc() as i32,
                    Err(e) => return FormulaValue::Error(e),
                };
                let factor = 10f64.powi(digits);
                checked_num((x * factor).trunc() / factor)
            }
            "INT" => match self.eval_num_arg(args, 0) {
                Ok(x) => FormulaValue::Number(x.floor()),
                Err(e) => FormulaValue::Error(e),
            },
            "FLOOR" => {
                let x = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let sig = match self.eval_num_arg_opt(args, 1, 1.0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if sig.abs() < 1e-15 {
                    return FormulaValue::Error(FormulaError::DivZero);
                }
                checked_num((x / sig).floor() * sig)
            }
            "CEILING" => {
                let x = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let sig = match self.eval_num_arg_opt(args, 1, 1.0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if sig.abs() < 1e-15 {
                    return FormulaValue::Error(FormulaError::DivZero);
                }
                checked_num((x / sig).ceil() * sig)
            }
            "ABS" => match self.eval_num_arg(args, 0) {
                Ok(x) => FormulaValue::Number(x.abs()),
                Err(e) => FormulaValue::Error(e),
            },
            "SQRT" => match self.eval_num_arg(args, 0) {
                Ok(x) if x < 0.0 => FormulaValue::Error(FormulaError::Num),
                Ok(x) => FormulaValue::Number(x.sqrt()),
                Err(e) => FormulaValue::Error(e),
            },
            "POW" | "POWER" => {
                let base = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let exp = match self.eval_num_arg(args, 1) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                checked_num(base.powf(exp))
            }
            "MOD" => {
                let n = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let d = match self.eval_num_arg(args, 1) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if d.abs() < 1e-15 {
                    FormulaValue::Error(FormulaError::DivZero)
                } else {
                    checked_num(n - d * (n / d).floor())
                }
            }
            "SIGN" => match self.eval_num_arg(args, 0) {
                Ok(x) => {
                    let s = if x > 0.0 {
                        1.0
                    } else if x < 0.0 {
                        -1.0
                    } else {
                        0.0
                    };
                    FormulaValue::Number(s)
                }
                Err(e) => FormulaValue::Error(e),
            },
            "EXP" => match self.eval_num_arg(args, 0) {
                Ok(x) => checked_num(x.exp()),
                Err(e) => FormulaValue::Error(e),
            },
            "LN" => match self.eval_num_arg(args, 0) {
                Ok(x) if x <= 0.0 => FormulaValue::Error(FormulaError::Num),
                Ok(x) => checked_num(x.ln()),
                Err(e) => FormulaValue::Error(e),
            },
            "LOG10" => match self.eval_num_arg(args, 0) {
                Ok(x) if x <= 0.0 => FormulaValue::Error(FormulaError::Num),
                Ok(x) => checked_num(x.log10()),
                Err(e) => FormulaValue::Error(e),
            },
            "LOG" => {
                let x = match self.eval_num_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let base = match self.eval_num_arg_opt(args, 1, 10.0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if x <= 0.0 || base <= 0.0 || (base - 1.0).abs() < 1e-15 {
                    FormulaValue::Error(FormulaError::Num)
                } else {
                    checked_num(x.log(base))
                }
            }

            // ── Trigonometry ──
            "SIN" => match self.eval_num_arg(args, 0) {
                Ok(x) => checked_num(x.sin()),
                Err(e) => FormulaValue::Error(e),
            },
            "COS" => match self.eval_num_arg(args, 0) {
                Ok(x) => checked_num(x.cos()),
                Err(e) => FormulaValue::Error(e),
            },
            "TAN" => match self.eval_num_arg(args, 0) {
                Ok(x) => checked_num(x.tan()),
                Err(e) => FormulaValue::Error(e),
            },
            "ASIN" => match self.eval_num_arg(args, 0) {
                Ok(x) if !(-1.0..=1.0).contains(&x) => FormulaValue::Error(FormulaError::Num),
                Ok(x) => checked_num(x.asin()),
                Err(e) => FormulaValue::Error(e),
            },
            "ACOS" => match self.eval_num_arg(args, 0) {
                Ok(x) if !(-1.0..=1.0).contains(&x) => FormulaValue::Error(FormulaError::Num),
                Ok(x) => checked_num(x.acos()),
                Err(e) => FormulaValue::Error(e),
            },
            "ATAN" => match self.eval_num_arg(args, 0) {
                Ok(x) => checked_num(x.atan()),
                Err(e) => FormulaValue::Error(e),
            },
            "RADIAN" | "RADIANS" | "DEGTORAD" => match self.eval_num_arg(args, 0) {
                Ok(x) => checked_num(x.to_radians()),
                Err(e) => FormulaValue::Error(e),
            },
            "DEGREES" | "RADTODEG" => match self.eval_num_arg(args, 0) {
                Ok(x) => checked_num(x.to_degrees()),
                Err(e) => FormulaValue::Error(e),
            },

            // ── String Functions ──
            "LEFT" => {
                let s = match self.eval_str_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let n = match self.eval_num_arg_opt(args, 1, 1.0) {
                    Ok(v) if v < 0.0 => return FormulaValue::Error(FormulaError::Value),
                    Ok(v) => v.trunc() as usize,
                    Err(e) => return FormulaValue::Error(e),
                };
                FormulaValue::Text(s.chars().take(n).collect())
            }
            "RIGHT" => {
                let s = match self.eval_str_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let n = match self.eval_num_arg_opt(args, 1, 1.0) {
                    Ok(v) if v < 0.0 => return FormulaValue::Error(FormulaError::Value),
                    Ok(v) => v.trunc() as usize,
                    Err(e) => return FormulaValue::Error(e),
                };
                let chars: Vec<char> = s.chars().collect();
                let start = chars.len().saturating_sub(n);
                FormulaValue::Text(chars[start..].iter().collect())
            }
            "MID" => {
                if args.len() < 3 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let s = match self.eval_str_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let start_1 = match self.eval_num_arg(args, 1) {
                    Ok(v) if v < 1.0 => return FormulaValue::Error(FormulaError::Value),
                    Ok(v) => v.trunc() as usize,
                    Err(e) => return FormulaValue::Error(e),
                };
                let len = match self.eval_num_arg(args, 2) {
                    Ok(v) if v < 0.0 => return FormulaValue::Error(FormulaError::Value),
                    Ok(v) => v.trunc() as usize,
                    Err(e) => return FormulaValue::Error(e),
                };
                FormulaValue::Text(s.chars().skip(start_1 - 1).take(len).collect())
            }
            "LEN" => match self.eval_str_arg(args, 0) {
                Ok(s) => FormulaValue::Number(s.chars().count() as f64),
                Err(e) => FormulaValue::Error(e),
            },
            "CONCAT" | "CONCATENATE" => match self.collect_arg_values(args) {
                Ok(vals) => {
                    let mut out = String::new();
                    for v in vals {
                        if let Some(e) = v.as_error() {
                            return FormulaValue::Error(e);
                        }
                        out.push_str(&v.to_display_string());
                    }
                    FormulaValue::Text(out)
                }
                Err(e) => FormulaValue::Error(e),
            },
            "UPPER" => match self.eval_str_arg(args, 0) {
                Ok(s) => FormulaValue::Text(s.to_uppercase()),
                Err(e) => FormulaValue::Error(e),
            },
            "LOWER" => match self.eval_str_arg(args, 0) {
                Ok(s) => FormulaValue::Text(s.to_lowercase()),
                Err(e) => FormulaValue::Error(e),
            },
            "TRIM" => match self.eval_str_arg(args, 0) {
                Ok(s) => {
                    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
                    FormulaValue::Text(collapsed)
                }
                Err(e) => FormulaValue::Error(e),
            },
            "SUBSTITUTE" => {
                if args.len() < 3 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let text = match self.eval_str_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let old_text = match self.eval_str_arg(args, 1) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let new_text = match self.eval_str_arg(args, 2) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                if old_text.is_empty() {
                    return FormulaValue::Text(text);
                }
                if let Some(inst_expr) = args.get(3) {
                    let inst = match self.eval(inst_expr).to_number() {
                        Ok(v) if v >= 1.0 => v.trunc() as usize,
                        _ => return FormulaValue::Error(FormulaError::Value),
                    };
                    let mut out = String::new();
                    let mut rest = text.as_str();
                    let mut occ = 0usize;
                    while let Some(idx) = rest.find(&old_text) {
                        occ += 1;
                        out.push_str(&rest[..idx]);
                        if occ == inst {
                            out.push_str(&new_text);
                            out.push_str(&rest[idx + old_text.len()..]);
                            return FormulaValue::Text(out);
                        } else {
                            out.push_str(&old_text);
                            rest = &rest[idx + old_text.len()..];
                        }
                    }
                    out.push_str(rest);
                    FormulaValue::Text(out)
                } else {
                    FormulaValue::Text(text.replace(&old_text, &new_text))
                }
            }
            "FIND" => {
                if args.len() < 2 {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let needle = match self.eval_str_arg(args, 0) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let haystack = match self.eval_str_arg(args, 1) {
                    Ok(v) => v,
                    Err(e) => return FormulaValue::Error(e),
                };
                let start_1 = match self.eval_num_arg_opt(args, 2, 1.0) {
                    Ok(v) if v < 1.0 => return FormulaValue::Error(FormulaError::Value),
                    Ok(v) => v.trunc() as usize,
                    Err(e) => return FormulaValue::Error(e),
                };
                let hay_chars: Vec<char> = haystack.chars().collect();
                if start_1 - 1 > hay_chars.len() {
                    return FormulaValue::Error(FormulaError::Value);
                }
                let slice: String = hay_chars[start_1 - 1..].iter().collect();
                if let Some(byte_pos) = slice.find(&needle) {
                    let char_off = slice[..byte_pos].chars().count();
                    FormulaValue::Number((start_1 + char_off) as f64)
                } else {
                    FormulaValue::Error(FormulaError::Value)
                }
            }

            // ── Date & Time Functions ──
            "TODAY" => FormulaValue::Text(self.clock.date_string()),
            "NOW" => FormulaValue::Text(self.clock.datetime_string()),
            "YEAR" => match self.eval_str_arg(args, 0) {
                Ok(s) => match parse_date_ymd(&s) {
                    Some((y, _, _)) => FormulaValue::Number(f64::from(y)),
                    None => FormulaValue::Error(FormulaError::Value),
                },
                Err(e) => FormulaValue::Error(e),
            },
            "MONTH" => match self.eval_str_arg(args, 0) {
                Ok(s) => match parse_date_ymd(&s) {
                    Some((_, m, _)) => FormulaValue::Number(f64::from(m)),
                    None => FormulaValue::Error(FormulaError::Value),
                },
                Err(e) => FormulaValue::Error(e),
            },
            "DAY" => match self.eval_str_arg(args, 0) {
                Ok(s) => match parse_date_ymd(&s) {
                    Some((_, _, d)) => FormulaValue::Number(f64::from(d)),
                    None => FormulaValue::Error(FormulaError::Value),
                },
                Err(e) => FormulaValue::Error(e),
            },

            _ => FormulaValue::Error(FormulaError::Name),
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers: Merged Cells, Directions, Criteria, Formatting, Date Parsing
// ---------------------------------------------------------------------------

fn resolve_merged_anchor(table: &Table, row: usize, col: usize) -> Option<(usize, usize)> {
    if row >= table.rows.len() || col >= usize::from(table.col_count) {
        return None;
    }
    for (r_idx, r) in table.rows.iter().enumerate() {
        for cell in &r.cells {
            let c0 = usize::from(cell.col);
            let r0 = r_idx;
            let c_span = usize::from(cell.col_span.max(1));
            let r_span = usize::from(cell.row_span.max(1));
            if row >= r0 && row < r0 + r_span && col >= c0 && col < c0 + c_span {
                return Some((r0, c0));
            }
        }
    }
    None
}

fn read_cell_value(table: &Table, row: usize, col: usize) -> FormulaValue {
    let Some((ar, ac)) = resolve_merged_anchor(table, row, col) else {
        return FormulaValue::Error(FormulaError::Ref);
    };
    let Some(cell) = table.cell(ar, ac) else {
        return FormulaValue::Error(FormulaError::Ref);
    };
    let raw = cell.plain_text();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return FormulaValue::Empty;
    }
    if trimmed.starts_with('#') {
        match trimmed.to_ascii_uppercase().as_str() {
            "#CYCLE!" => return FormulaValue::Error(FormulaError::Cycle),
            "#DIV/0!" => return FormulaValue::Error(FormulaError::DivZero),
            "#REF!" => return FormulaValue::Error(FormulaError::Ref),
            "#VALUE!" => return FormulaValue::Error(FormulaError::Value),
            "#NAME?" => return FormulaValue::Error(FormulaError::Name),
            "#NUM!" => return FormulaValue::Error(FormulaError::Num),
            "#N/A" => return FormulaValue::Error(FormulaError::Na),
            _ => {}
        }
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

fn expand_direction(table: &Table, row: usize, col: usize, dir: Direction) -> Vec<(usize, usize)> {
    let mut coords = Vec::new();
    match dir {
        Direction::Above => {
            for r in 0..row {
                coords.push((r, col));
            }
        }
        Direction::Below => {
            for r in (row + 1)..table.rows.len() {
                coords.push((r, col));
            }
        }
        Direction::Left => {
            for c in 0..col {
                coords.push((row, c));
            }
        }
        Direction::Right => {
            for c in (col + 1)..usize::from(table.col_count) {
                coords.push((row, c));
            }
        }
    }
    coords
}

fn parse_numeric_text(text: &str) -> Option<f64> {
    let mut s = text.trim().to_string();
    if s.is_empty() {
        return None;
    }
    let is_percent = s.ends_with('%');
    if is_percent {
        s.pop();
    }
    let cleaned = s
        .replace([',', '₩', '$', '€', '¥', '원'], "")
        .trim()
        .to_string();
    let val = cleaned.parse::<f64>().ok()?;
    if val.is_nan() || val.is_infinite() {
        return None;
    }
    Some(if is_percent { val / 100.0 } else { val })
}

fn checked_num(v: f64) -> FormulaValue {
    if v.is_nan() || v.is_infinite() {
        FormulaValue::Error(FormulaError::Num)
    } else {
        FormulaValue::Number(v)
    }
}

fn variance(nums: &[f64], sample: bool) -> FormulaValue {
    let n = nums.len();
    if (sample && n < 2) || (!sample && n == 0) {
        return FormulaValue::Error(FormulaError::DivZero);
    }
    let mean = nums.iter().sum::<f64>() / n as f64;
    let sum_sq: f64 = nums.iter().map(|x| (x - mean).powi(2)).sum();
    let denom = if sample { (n - 1) as f64 } else { n as f64 };
    checked_num(sum_sq / denom)
}

fn compare_values(a: &FormulaValue, b: &FormulaValue) -> std::cmp::Ordering {
    match (a, b) {
        (FormulaValue::Number(x), FormulaValue::Number(y)) => {
            if (x - y).abs() <= 1e-12 {
                std::cmp::Ordering::Equal
            } else {
                x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
            }
        }
        (FormulaValue::Bool(x), FormulaValue::Bool(y)) => x.cmp(y),
        (FormulaValue::Empty, FormulaValue::Empty) => std::cmp::Ordering::Equal,
        (FormulaValue::Empty, FormulaValue::Number(y)) => {
            if y.abs() <= 1e-12 {
                std::cmp::Ordering::Equal
            } else {
                0.0f64.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
            }
        }
        (FormulaValue::Number(x), FormulaValue::Empty) => {
            if x.abs() <= 1e-12 {
                std::cmp::Ordering::Equal
            } else {
                x.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
            }
        }
        _ => a
            .to_display_string()
            .to_lowercase()
            .cmp(&b.to_display_string().to_lowercase()),
    }
}

fn matches_criteria(val: &FormulaValue, criteria: &FormulaValue) -> bool {
    match criteria {
        FormulaValue::Number(target) => match val {
            FormulaValue::Number(n) => (n - target).abs() <= 1e-12,
            _ => false,
        },
        FormulaValue::Bool(tb) => matches!(val, FormulaValue::Bool(b) if b == tb),
        FormulaValue::Empty => matches!(val, FormulaValue::Empty),
        FormulaValue::Error(e) => matches!(val, FormulaValue::Error(ve) if ve == e),
        FormulaValue::Text(crit) => {
            let c = crit.trim();
            for (prefix, op) in [
                (">=", BinOp::Ge),
                ("<=", BinOp::Le),
                ("<>", BinOp::Neq),
                ("!=", BinOp::Neq),
                (">", BinOp::Gt),
                ("<", BinOp::Lt),
                ("=", BinOp::Eq),
            ] {
                if let Some(rest) = c.strip_prefix(prefix) {
                    let rhs_str = rest.trim();
                    let rhs_val = if let Some(n) = parse_numeric_text(rhs_str) {
                        FormulaValue::Number(n)
                    } else if rhs_str.is_empty() {
                        FormulaValue::Empty
                    } else {
                        FormulaValue::Text(rhs_str.to_string())
                    };
                    if matches!(op, BinOp::Eq) && (rhs_str.contains('*') || rhs_str.contains('?')) {
                        return wildcard_match(&val.to_display_string(), rhs_str);
                    }
                    let ord = compare_values(val, &rhs_val);
                    return match op {
                        BinOp::Eq => ord == std::cmp::Ordering::Equal,
                        BinOp::Neq => ord != std::cmp::Ordering::Equal,
                        BinOp::Lt => ord == std::cmp::Ordering::Less,
                        BinOp::Le => ord != std::cmp::Ordering::Greater,
                        BinOp::Gt => ord == std::cmp::Ordering::Greater,
                        BinOp::Ge => ord != std::cmp::Ordering::Less,
                        _ => false,
                    };
                }
            }
            if c.contains('*') || c.contains('?') {
                return wildcard_match(&val.to_display_string(), c);
            }
            if let Some(n) = parse_numeric_text(c)
                && let FormulaValue::Number(vn) = val
            {
                return (vn - n).abs() <= 1e-12;
            }
            val.to_display_string().eq_ignore_ascii_case(c)
        }
    }
}

fn wildcard_match(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn parse_date_ymd(s: &str) -> Option<(i32, u32, u32)> {
    let date_part = s.trim().split([' ', 'T']).next()?;
    let sep = if date_part.contains('-') {
        '-'
    } else if date_part.contains('/') {
        '/'
    } else if date_part.contains('.') {
        '.'
    } else {
        return None;
    };
    let parts: Vec<&str> = date_part.split(sep).filter(|p| !p.is_empty()).collect();
    if parts.len() != 3 {
        return None;
    }
    let y: i32 = parts[0].parse().ok()?;
    let m: u32 = parts[1].parse().ok()?;
    let d: u32 = parts[2].parse().ok()?;
    if (1..=12).contains(&m) && (1..=31).contains(&d) {
        Some((y, m, d))
    } else {
        None
    }
}

fn format_number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn format_value_preserving_style(val: &FormulaValue, original_text: Option<&str>) -> String {
    match val {
        FormulaValue::Number(n) => {
            if let Some(orig) = original_text.map(str::trim)
                && !orig.is_empty()
                && !orig.starts_with('#')
            {
                if orig.ends_with('%') {
                    let pct = n * 100.0;
                    return format!("{}%", format_number(pct));
                }
                if orig.contains(',') && (n - n.round()).abs() < 1e-9 && n.abs() < 1e15 {
                    let grouped = format_with_commas(n.round() as i64);
                    if orig.starts_with('₩') {
                        return format!("₩{grouped}");
                    } else if orig.starts_with('$') {
                        return format!("${grouped}");
                    } else if orig.ends_with('원') {
                        return format!("{grouped}원");
                    }
                    return grouped;
                }
            }
            format_number(*n)
        }
        _ => val.to_display_string(),
    }
}

fn format_with_commas(v: i64) -> String {
    let neg = v < 0;
    let digits = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if neg {
        out.push('-');
    }
    out.chars().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::HwpUnit;

    fn sample_table(rows: &[&[&str]]) -> Table {
        let r_cnt = rows.len() as u16;
        let c_cnt = rows.first().map(|r| r.len()).unwrap_or(1) as u16;
        let mut tbl = Table::new_grid(1, r_cnt, c_cnt, HwpUnit::from_mm(150.0));
        for (ri, r) in rows.iter().enumerate() {
            for (ci, txt) in r.iter().enumerate() {
                if let Some(cell) = tbl.cell_mut(ri, ci) {
                    cell.paragraphs = vec![Paragraph::from_text(*txt)];
                }
            }
        }
        tbl
    }

    #[test]
    fn operators_refs_ranges_and_directions() {
        let tbl = sample_table(&[&["10", "20", "30"], &["40", "50", "60"], &["0", "0", "0"]]);
        assert_eq!(
            eval_cell_formula(&tbl, 2, 0, "=A1 + $B$1 * 2").unwrap(),
            50.0
        );
        assert_eq!(eval_cell_formula(&tbl, 2, 0, "=2^3^2").unwrap(), 512.0);
        assert_eq!(eval_cell_formula(&tbl, 2, 0, "=10 % 3").unwrap(), 1.0);
        assert_eq!(eval_cell_formula(&tbl, 2, 0, "=50% * 200").unwrap(), 100.0);
        assert_eq!(eval_cell_formula(&tbl, 2, 0, "=SUM(ABOVE)").unwrap(), 50.0);
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=SUM(LEFT)").unwrap(), 30.0);
        assert_eq!(eval_cell_formula(&tbl, 0, 0, "=SUM(RIGHT)").unwrap(), 50.0);
        assert_eq!(eval_cell_formula(&tbl, 0, 0, "=SUM(BELOW)").unwrap(), 40.0);
        assert_eq!(eval_cell_formula(&tbl, 2, 2, "=SUM(B2:A1)").unwrap(), 120.0);
        assert_eq!(
            eval_cell_formula(&tbl, 2, 2, "=R1C1 + R[-1]C[-1]").unwrap(),
            60.0
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 2, 2, "=\"합계: \" & SUM(A1:C1)"),
            FormulaValue::Text("합계: 60".to_string())
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 2, 2, "=A1 < B1"),
            FormulaValue::Bool(true)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 2, 2, "=A1 <> B1"),
            FormulaValue::Bool(true)
        );
    }

    #[test]
    fn aggregate_and_statistical_functions() {
        let tbl = sample_table(&[
            &["Apple", "10", "100"],
            &["Banana", "20", "200"],
            &["Apple", "30", "300"],
            &["", "40", "400"],
        ]);
        assert_eq!(eval_cell_formula(&tbl, 3, 2, "=SUM(B1:B4)").unwrap(), 100.0);
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=AVERAGE(B1:B4)").unwrap(),
            25.0
        );
        assert_eq!(eval_cell_formula(&tbl, 3, 2, "=AVG(B1:B4)").unwrap(), 25.0);
        assert_eq!(eval_cell_formula(&tbl, 3, 2, "=COUNT(A1:B4)").unwrap(), 4.0);
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=COUNTA(A1:B4)").unwrap(),
            7.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=COUNTBLANK(A1:B4)").unwrap(),
            1.0
        );
        assert_eq!(eval_cell_formula(&tbl, 3, 2, "=MIN(B1:B4)").unwrap(), 10.0);
        assert_eq!(eval_cell_formula(&tbl, 3, 2, "=MAX(B1:B4)").unwrap(), 40.0);
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=PRODUCT(B1:B3)").unwrap(),
            6000.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=MEDIAN(B1:B4)").unwrap(),
            25.0
        );
        assert!((eval_cell_formula(&tbl, 3, 2, "=VARP(B1:B4)").unwrap() - 125.0).abs() < 1e-6);
        assert!(
            (eval_cell_formula(&tbl, 3, 2, "=STDEVP(B1:B4)").unwrap() - 125.0f64.sqrt()).abs()
                < 1e-6
        );
        assert!((eval_cell_formula(&tbl, 3, 2, "=VAR(B1:B4)").unwrap() - 500.0 / 3.0).abs() < 1e-6);
        assert!(
            (eval_cell_formula(&tbl, 3, 2, "=STDEV(B1:B4)").unwrap() - (500.0 / 3.0f64).sqrt())
                .abs()
                < 1e-6
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=RANK(30, B1:B4)").unwrap(),
            2.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=RANK(30, B1:B4, 1)").unwrap(),
            3.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=PERCENT(25, 200)").unwrap(),
            12.5
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=SUMIF(A1:A4, \"Apple\", C1:C4)").unwrap(),
            400.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=COUNTIF(B1:B4, \">=20\")").unwrap(),
            3.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 3, 2, "=AVERAGEIF(A1:A4, \"App*\", B1:B4)").unwrap(),
            20.0
        );
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn math_trig_logic_string_date_info_functions() {
        let tbl = sample_table(&[&["hello world", "42", ""]]);
        let clk = FormulaClock::new(2026, 12, 21, 9, 30, 45);

        // Math & Trig
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=ROUND(3.14159, 2)").unwrap(),
            3.14
        );
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=ROUNDUP(3.11, 1)").unwrap(),
            3.2
        );
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=ROUNDDOWN(3.19, 1)").unwrap(),
            3.1
        );
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=INT(-3.2)").unwrap(), -4.0);
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=FLOOR(17, 5)").unwrap(),
            15.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=CEILING(17, 5)").unwrap(),
            20.0
        );
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=ABS(-9)").unwrap(), 9.0);
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=SQRT(81)").unwrap(), 9.0);
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=POWER(2, 10)").unwrap(),
            1024.0
        );
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=POW(3, 3)").unwrap(), 27.0);
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=MOD(10, 3)").unwrap(), 1.0);
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=SIGN(-5)").unwrap(), -1.0);
        assert!((eval_cell_formula(&tbl, 0, 2, "=LOG10(1000)").unwrap() - 3.0).abs() < 1e-9);
        assert!((eval_cell_formula(&tbl, 0, 2, "=LOG(8, 2)").unwrap() - 3.0).abs() < 1e-9);
        assert!((eval_cell_formula(&tbl, 0, 2, "=LN(EXP(2))").unwrap() - 2.0).abs() < 1e-9);
        assert!(
            (eval_cell_formula(&tbl, 0, 2, "=PI()").unwrap() - std::f64::consts::PI).abs() < 1e-9
        );
        assert!((eval_cell_formula(&tbl, 0, 2, "=SIN(RADIAN(90))").unwrap() - 1.0).abs() < 1e-9);
        assert!((eval_cell_formula(&tbl, 0, 2, "=COS(DEGTORAD(0))").unwrap() - 1.0).abs() < 1e-9);
        assert!((eval_cell_formula(&tbl, 0, 2, "=RADTODEG(PI())").unwrap() - 180.0).abs() < 1e-9);

        // Logic
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=IF(1<2, 10, 20)").unwrap(),
            10.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=IFS(1>2, 10, 2=2, 99)").unwrap(),
            99.0
        );
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=IFERROR(1/0, 77)").unwrap(),
            77.0
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=AND(TRUE(), 1)"),
            FormulaValue::Bool(true)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=OR(FALSE(), 0, 1)"),
            FormulaValue::Bool(true)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=NOT(FALSE)"),
            FormulaValue::Bool(true)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=XOR(TRUE, FALSE)"),
            FormulaValue::Bool(true)
        );

        // String
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=LEFT(A1, 5)"),
            FormulaValue::Text("hello".into())
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=RIGHT(A1, 5)"),
            FormulaValue::Text("world".into())
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=MID(A1, 7, 5)"),
            FormulaValue::Text("world".into())
        );
        assert_eq!(eval_cell_formula(&tbl, 0, 2, "=LEN(A1)").unwrap(), 11.0);
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=CONCAT(\"A\", \"-\", B1)"),
            FormulaValue::Text("A-42".into())
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=UPPER(A1)"),
            FormulaValue::Text("HELLO WORLD".into())
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=LOWER(\"ABC\")"),
            FormulaValue::Text("abc".into())
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=TRIM(\"  a   b  \")"),
            FormulaValue::Text("a b".into())
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=SUBSTITUTE(\"a-b-b\", \"b\", \"x\", 2)"),
            FormulaValue::Text("a-b-x".into())
        );
        assert_eq!(
            eval_cell_formula(&tbl, 0, 2, "=FIND(\"world\", A1)").unwrap(),
            7.0
        );

        // Date & Info
        assert_eq!(
            eval_cell_formula_value_with_clock(&tbl, 0, 2, "=TODAY()", clk),
            FormulaValue::Text("2026-12-21".into())
        );
        assert_eq!(
            eval_cell_formula_value_with_clock(&tbl, 0, 2, "=NOW()", clk),
            FormulaValue::Text("2026-12-21 09:30:45".into())
        );
        assert_eq!(
            eval_cell_formula_value_with_clock(&tbl, 0, 2, "=YEAR(TODAY())", clk),
            FormulaValue::Number(2026.0)
        );
        assert_eq!(
            eval_cell_formula_value_with_clock(&tbl, 0, 2, "=MONTH(TODAY())", clk),
            FormulaValue::Number(12.0)
        );
        assert_eq!(
            eval_cell_formula_value_with_clock(&tbl, 0, 2, "=DAY(TODAY())", clk),
            FormulaValue::Number(21.0)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=ISBLANK(C1)"),
            FormulaValue::Bool(true)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=ISNUMBER(B1)"),
            FormulaValue::Bool(true)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=ISERROR(1/0)"),
            FormulaValue::Bool(true)
        );

        // Standard Error Tokens
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=1/0"),
            FormulaValue::Error(FormulaError::DivZero)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=Z99"),
            FormulaValue::Error(FormulaError::Ref)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=A1 + 1"),
            FormulaValue::Error(FormulaError::Value)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=NO_SUCH_FN(1)"),
            FormulaValue::Error(FormulaError::Name)
        );
        assert_eq!(
            eval_cell_formula_value(&tbl, 0, 2, "=IFS(FALSE, 1)"),
            FormulaValue::Error(FormulaError::Na)
        );
    }

    #[test]
    fn dag_topological_order_and_cycle_detection() {
        let mut tbl = sample_table(&[&["10", "0", "0", "0"], &["0", "0", "0", "0"]]);
        // Deep chain: D1 -> C1 -> B1 -> A1 (must resolve in single DAG run!)
        tbl.cell_mut(0, 1).unwrap().formula = Some("=A1 * 2".to_string()); // 20
        tbl.cell_mut(0, 2).unwrap().formula = Some("=B1 + 5".to_string()); // 25
        tbl.cell_mut(0, 3).unwrap().formula = Some("=C1 * 4".to_string()); // 100

        // Cycle: A2 <-> B2, and C2 depends on B2 -> all 3 must become #CYCLE!
        tbl.cell_mut(1, 0).unwrap().formula = Some("=B2 + 1".to_string());
        tbl.cell_mut(1, 1).unwrap().formula = Some("=A2 + 1".to_string());
        tbl.cell_mut(1, 2).unwrap().formula = Some("=B2 * 10".to_string());

        let rep = recalculate_table_report(&mut tbl).unwrap();
        assert_eq!(rep.evaluated_cells, 6);
        assert_eq!(tbl.cell(0, 1).unwrap().plain_text(), "20");
        assert_eq!(tbl.cell(0, 2).unwrap().plain_text(), "25");
        assert_eq!(tbl.cell(0, 3).unwrap().plain_text(), "100");
        assert_eq!(tbl.cell(1, 0).unwrap().plain_text(), "#CYCLE!");
        assert_eq!(tbl.cell(1, 1).unwrap().plain_text(), "#CYCLE!");
        assert_eq!(tbl.cell(1, 2).unwrap().plain_text(), "#CYCLE!");
        assert_eq!(rep.cycle_cells.len(), 3);
    }
}
