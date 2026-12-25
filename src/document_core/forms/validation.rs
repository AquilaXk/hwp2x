//! Declarative Form Schema Validator, built-in Korean validators (`KoreanRrn`, `KoreanBrn`,
//! `KoreanPhone`, `Email`, `PostalCode5`), ReDoS-safe [`BoundedRegex`] matching, cross-field
//! conditional rules (`required_if`), and topological calculated-field DAG evaluation with
//! cycle detection.

use crate::document_core::forms::runtime::{FormRuntime, FormValue, parse_numeric_str};
use crate::document_core::query_optimizer::BoundedRegex;
use crate::model::CheckState;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use thiserror::Error;

/// Calendar date (`YYYY-MM-DD`) with real Gregorian leap-year validation (zero `std::time`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SimpleDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl SimpleDate {
    /// Constructs a validated Gregorian calendar date.
    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        if !(1..=12).contains(&month) {
            return None;
        }
        let max_day = days_in_month(year, month);
        if day < 1 || day > max_day {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// Parses `YYYY-MM-DD`, `YYYY.MM.DD`, `YYYY/MM/DD`, or compact `YYYYMMDD`.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit()) {
            let y: i32 = s[0..4].parse().ok()?;
            let m: u8 = s[4..6].parse().ok()?;
            let d: u8 = s[6..8].parse().ok()?;
            return Self::new(y, m, d);
        }
        let sep = if s.contains('-') {
            '-'
        } else if s.contains('.') {
            '.'
        } else if s.contains('/') {
            '/'
        } else {
            return None;
        };
        let parts: Vec<&str> = s.split(sep).collect();
        if parts.len() != 3 || parts[0].len() != 4 {
            return None;
        }
        let y: i32 = parts[0].parse().ok()?;
        let m: u8 = parts[1].parse().ok()?;
        let d: u8 = parts[2].parse().ok()?;
        Self::new(y, m, d)
    }
}

impl fmt::Display for SimpleDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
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
        _ => 0,
    }
}

/// Declarative per-field validation rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "camelCase")]
pub enum ValidationRule {
    Required,
    MinLen(usize),
    MaxLen(usize),
    NumericRange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
    },
    DateRange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<SimpleDate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<SimpleDate>,
    },
    /// ReDoS-safe regular expression powered by [`BoundedRegex`] (Thompson NFA, `O(N * M)`).
    Regex {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Korean Resident / Foreigner Registration Number (`주민등록번호` / `외국인등록번호`) checksum.
    KoreanRrn,
    /// Korean Business Registration Number (`사업자등록번호`) 10-digit NTS weighted checksum.
    KoreanBrn,
    /// Korean phone number (mobile `010..019`, area codes `02`/`031..064`, `070`/`050X`, `15XX..18XX`).
    KoreanPhone,
    /// Standard email address syntax validation.
    Email,
    /// Korean 5-digit road-address postal code (`01000`–`63999`).
    PostalCode5,
}

impl ValidationRule {
    pub fn rule_name(&self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::MinLen(_) => "minLen",
            Self::MaxLen(_) => "maxLen",
            Self::NumericRange { .. } => "numericRange",
            Self::DateRange { .. } => "dateRange",
            Self::Regex { .. } => "regex",
            Self::KoreanRrn => "koreanRrn",
            Self::KoreanBrn => "koreanBrn",
            Self::KoreanPhone => "koreanPhone",
            Self::Email => "email",
            Self::PostalCode5 => "postalCode5",
        }
    }
}

/// Cross-field predicate governing conditional validation rules (e.g. `required_if`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum FieldCondition {
    Equals { field: String, value: String },
    NotEquals { field: String, value: String },
    NotEmpty { field: String },
    IsEmpty { field: String },
    Checked { field: String },
    Unchecked { field: String },
    GreaterThan { field: String, threshold: f64 },
    LessThan { field: String, threshold: f64 },
    All(Vec<FieldCondition>),
    Any(Vec<FieldCondition>),
}

impl FieldCondition {
    /// Evaluates this condition against the current [`FormRuntime`] state.
    pub fn evaluate(&self, runtime: &FormRuntime) -> bool {
        match self {
            Self::Equals { field, value } => {
                runtime.get_text_value(field).as_deref() == Some(value.as_str())
            }
            Self::NotEquals { field, value } => {
                runtime.get_text_value(field).as_deref() != Some(value.as_str())
            }
            Self::NotEmpty { field } => !is_field_effectively_empty(runtime, field),
            Self::IsEmpty { field } => is_field_effectively_empty(runtime, field),
            Self::Checked { field } => runtime
                .get_value(field)
                .is_some_and(|v| *v == FormValue::Check(CheckState::Checked) || v.as_bool()),
            Self::Unchecked { field } => !runtime
                .get_value(field)
                .is_some_and(|v| *v == FormValue::Check(CheckState::Checked) || v.as_bool()),
            Self::GreaterThan { field, threshold } => runtime
                .get_numeric_value(field)
                .is_some_and(|n| n > *threshold),
            Self::LessThan { field, threshold } => runtime
                .get_numeric_value(field)
                .is_some_and(|n| n < *threshold),
            Self::All(conds) => conds.iter().all(|c| c.evaluate(runtime)),
            Self::Any(conds) => conds.iter().any(|c| c.evaluate(runtime)),
        }
    }
}

/// Conditional validation rule applied to `target_field` whenever `when` evaluates to `true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionalRule {
    pub target_field: String,
    pub when: FieldCondition,
    pub rule: ValidationRule,
}

/// Declarative calculated-field binding evaluated in topological dependency order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalculatedField {
    pub target_field: String,
    pub expression: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<usize>,
}

/// Single validation failure reported by [`FormSchema::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormValidationIssue {
    pub field_id: String,
    pub rule: String,
    pub message: String,
}

/// Aggregate result of validating a [`FormRuntime`] against a [`FormSchema`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormValidationReport {
    pub valid: bool,
    pub issues: Vec<FormValidationIssue>,
}

impl FormValidationReport {
    pub fn is_valid(&self) -> bool {
        self.valid
    }

    pub fn error_count(&self) -> usize {
        self.issues.len()
    }

    pub fn errors_for(&self, field_id: &str) -> Vec<&FormValidationIssue> {
        self.issues
            .iter()
            .filter(|i| i.field_id == field_id)
            .collect()
    }
}

/// Errors returned while compiling or evaluating the calculated-field DAG.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CalcGraphError {
    #[error("formula parse error in field '{field}': {message}")]
    ParseError { field: String, message: String },
    #[error("cyclic dependency detected in calculated fields: {}", cycle.join(" -> "))]
    CycleDetected { cycle: Vec<String> },
    #[error("division by zero while evaluating field '{field}'")]
    DivisionByZero { field: String },
    #[error("unknown function '{name}' in calculated field '{field}'")]
    UnknownFunction { field: String, name: String },
    #[error(
        "invalid argument count for '{name}' in field '{field}': expected {expected}, got {got}"
    )]
    InvalidArity {
        field: String,
        name: String,
        expected: String,
        got: usize,
    },
    #[error("non-finite numeric result while evaluating field '{field}'")]
    NonFiniteResult { field: String },
}

/// Deterministic summary of a topological calculated-field evaluation pass.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CalcReport {
    pub evaluated_order: Vec<String>,
    pub values: BTreeMap<String, f64>,
}

/// Complete declarative form schema combining field rules, conditional rules, and calculated DAGs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FormSchema {
    pub rules: BTreeMap<String, Vec<ValidationRule>>,
    #[serde(default)]
    pub conditional_rules: Vec<ConditionalRule>,
    #[serde(default)]
    pub calculated_fields: Vec<CalculatedField>,
}

impl FormSchema {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a [`ValidationRule`] to `field_id`.
    pub fn field_rule(mut self, field_id: impl Into<String>, rule: ValidationRule) -> Self {
        self.rules.entry(field_id.into()).or_default().push(rule);
        self
    }

    /// Shorthand for attaching [`ValidationRule::Required`] to `field_id`.
    pub fn required(self, field_id: impl Into<String>) -> Self {
        self.field_rule(field_id, ValidationRule::Required)
    }

    /// Adds a cross-field `required_if` rule: `target_field` is required whenever `when` is true.
    pub fn required_if(mut self, target_field: impl Into<String>, when: FieldCondition) -> Self {
        self.conditional_rules.push(ConditionalRule {
            target_field: target_field.into(),
            when,
            rule: ValidationRule::Required,
        });
        self
    }

    /// Adds an arbitrary conditional [`ValidationRule`] on `target_field` gated by `when`.
    pub fn rule_if(
        mut self,
        target_field: impl Into<String>,
        when: FieldCondition,
        rule: ValidationRule,
    ) -> Self {
        self.conditional_rules.push(ConditionalRule {
            target_field: target_field.into(),
            when,
            rule,
        });
        self
    }

    /// Adds a calculated field formula (e.g. `"subtotal * 1.1"`).
    pub fn calculated(
        mut self,
        target_field: impl Into<String>,
        expression: impl Into<String>,
    ) -> Self {
        self.calculated_fields.push(CalculatedField {
            target_field: target_field.into(),
            expression: expression.into(),
            precision: None,
        });
        self
    }

    /// Adds a calculated field formula with fixed decimal rounding precision.
    pub fn calculated_rounded(
        mut self,
        target_field: impl Into<String>,
        expression: impl Into<String>,
        precision: usize,
    ) -> Self {
        self.calculated_fields.push(CalculatedField {
            target_field: target_field.into(),
            expression: expression.into(),
            precision: Some(precision),
        });
        self
    }

    /// Evaluates all calculated fields in topological DAG order and writes results into `runtime`.
    pub fn evaluate_calculations(
        &self,
        runtime: &mut FormRuntime,
    ) -> std::result::Result<CalcReport, CalcGraphError> {
        evaluate_calculated_fields(&self.calculated_fields, runtime)
    }

    /// Validates all unconditional and active conditional rules against `runtime`.
    pub fn validate(&self, runtime: &FormRuntime) -> FormValidationReport {
        let mut issues = Vec::new();

        for (field_id, field_rules) in &self.rules {
            for rule in field_rules {
                if let Some(msg) = check_rule(runtime, field_id, rule) {
                    issues.push(FormValidationIssue {
                        field_id: field_id.clone(),
                        rule: rule.rule_name().to_string(),
                        message: msg,
                    });
                }
            }
        }

        for cond in &self.conditional_rules {
            if cond.when.evaluate(runtime)
                && let Some(msg) = check_rule(runtime, &cond.target_field, &cond.rule)
            {
                issues.push(FormValidationIssue {
                    field_id: cond.target_field.clone(),
                    rule: format!("conditional:{}", cond.rule.rule_name()),
                    message: msg,
                });
            }
        }

        FormValidationReport {
            valid: issues.is_empty(),
            issues,
        }
    }

    /// Evaluates the calculated-field DAG first, then validates all schema rules against the updated runtime.
    pub fn evaluate_and_validate(
        &self,
        runtime: &mut FormRuntime,
    ) -> std::result::Result<(CalcReport, FormValidationReport), CalcGraphError> {
        let calc = self.evaluate_calculations(runtime)?;
        let report = self.validate(runtime);
        Ok((calc, report))
    }
}

fn is_field_effectively_empty(runtime: &FormRuntime, field_id: &str) -> bool {
    if let Some(val) = runtime.get_value(field_id) {
        return val.is_empty();
    }
    // Support validating a radio button group by its `group_name`.
    if let Some(selected) = runtime.radio_group_value(field_id) {
        return selected.trim().is_empty();
    }
    true
}

fn check_rule(runtime: &FormRuntime, field_id: &str, rule: &ValidationRule) -> Option<String> {
    let is_empty = is_field_effectively_empty(runtime, field_id);
    if matches!(rule, ValidationRule::Required) {
        return is_empty.then(|| format!("Field '{field_id}' is required"));
    }
    // Non-required rules skip empty values (combine with `Required` when mandatory).
    if is_empty {
        return None;
    }

    let text = runtime.get_text_value(field_id).unwrap_or_default();
    let trimmed = text.trim();

    match rule {
        ValidationRule::Required => unreachable!(),
        ValidationRule::MinLen(min) => {
            let len = trimmed.chars().count();
            (len < *min).then(|| {
                format!("Field '{field_id}' length {len} is shorter than minimum {min}")
            })
        }
        ValidationRule::MaxLen(max) => {
            let len = trimmed.chars().count();
            (len > *max).then(|| {
                format!("Field '{field_id}' length {len} exceeds maximum {max}")
            })
        }
        ValidationRule::NumericRange { min, max } => {
            let Some(val) = runtime
                .get_numeric_value(field_id)
                .or_else(|| parse_numeric_str(trimmed))
            else {
                return Some(format!("Field '{field_id}' must be a valid number"));
            };
            if let Some(lo) = min
                && val < *lo
            {
                return Some(format!("Field '{field_id}' value {val} is less than minimum {lo}"));
            }
            if let Some(hi) = max
                && val > *hi
            {
                return Some(format!(
                    "Field '{field_id}' value {val} exceeds maximum {hi}"
                ));
            }
            None
        }
        ValidationRule::DateRange { min, max } => {
            let Some(date) = SimpleDate::parse(trimmed) else {
                return Some(format!(
                    "Field '{field_id}' value '{trimmed}' is not a valid calendar date"
                ));
            };
            if let Some(lo) = min
                && date < *lo
            {
                return Some(format!(
                    "Field '{field_id}' date {date} is earlier than minimum {lo}"
                ));
            }
            if let Some(hi) = max
                && date > *hi
            {
                return Some(format!(
                    "Field '{field_id}' date {date} is later than maximum {hi}"
                ));
            }
            None
        }
        ValidationRule::Regex { pattern, message } => match validate_bounded_regex(pattern, trimmed)
        {
            Ok(true) => None,
            Ok(false) => Some(
                message
                    .clone()
                    .unwrap_or_else(|| format!("Field '{field_id}' does not match pattern '{pattern}'")),
            ),
            Err(err) => Some(format!(
                "Field '{field_id}' regex pattern error: {err}"
            )),
        },
        ValidationRule::KoreanRrn => (!validate_korean_rrn(trimmed)).then(|| {
            format!("Field '{field_id}' is not a valid Korean Resident Registration Number (주민등록번호)")
        }),
        ValidationRule::KoreanBrn => (!validate_korean_brn(trimmed)).then(|| {
            format!("Field '{field_id}' is not a valid Korean Business Registration Number (사업자등록번호)")
        }),
        ValidationRule::KoreanPhone => (!validate_korean_phone(trimmed)).then(|| {
            format!("Field '{field_id}' is not a valid Korean phone number")
        }),
        ValidationRule::Email => {
            (!validate_email(trimmed)).then(|| format!("Field '{field_id}' is not a valid email address"))
        }
        ValidationRule::PostalCode5 => (!validate_postal_code5(trimmed)).then(|| {
            format!("Field '{field_id}' is not a valid 5-digit Korean postal code")
        }),
    }
}

// ── Built-In Validators (ReDoS-Safe BoundedRegex & Korean Standards) ───────

/// Matches `input` against `pattern` using the ReDoS-safe Thompson NFA [`BoundedRegex`] engine.
pub fn validate_bounded_regex(pattern: &str, input: &str) -> std::result::Result<bool, String> {
    let re = BoundedRegex::compile(pattern).map_err(|e| e.to_string())?;
    Ok(re.is_match(input))
}

/// Validates a Korean Resident Registration Number (`주민등록번호`, 13 digits `YYMMDD-GXXXXXX`)
/// or Foreigner Registration Number (`외국인등록번호`, gender digits `5..=8`).
///
/// Checks format, calendar date plausibility (`MM`/`DD` with century from gender digit),
/// and the official 12-weight modulo-11 check digit.
pub fn validate_korean_rrn(input: &str) -> bool {
    let trimmed = input.trim();
    let digits: Vec<u32> = if trimmed.contains('-') {
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() != 2 || parts[0].len() != 6 || parts[1].len() != 7 {
            return false;
        }
        let mut out = Vec::with_capacity(13);
        for b in parts[0].bytes().chain(parts[1].bytes()) {
            if !b.is_ascii_digit() {
                return false;
            }
            out.push(u32::from(b - b'0'));
        }
        out
    } else if trimmed.len() == 13 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        trimmed.bytes().map(|b| u32::from(b - b'0')).collect()
    } else {
        return false;
    };

    if digits.len() != 13 {
        return false;
    }

    let yy = (digits[0] * 10 + digits[1]) as i32;
    let mm = (digits[2] * 10 + digits[3]) as u8;
    let dd = (digits[4] * 10 + digits[5]) as u8;
    let gender = digits[6];

    let century = match gender {
        9 | 0 => 1800,
        1 | 2 | 5 | 6 => 1900,
        3 | 4 | 7 | 8 => 2000,
        _ => return false,
    };

    if SimpleDate::new(century + yy, mm, dd).is_none() {
        return false;
    }

    const WEIGHTS: [u32; 12] = [2, 3, 4, 5, 6, 7, 8, 9, 2, 3, 4, 5];
    let weighted_sum: u32 = digits[0..12]
        .iter()
        .zip(WEIGHTS.iter())
        .map(|(&d, &w)| d * w)
        .sum();

    let is_foreigner = matches!(gender, 5..=8);
    let expected = if is_foreigner {
        (13 - (weighted_sum % 11)) % 10
    } else {
        (11 - (weighted_sum % 11)) % 10
    };

    digits[12] == expected
}

/// Validates a Korean Business Registration Number (`사업자등록번호`, `XXX-XX-XXXXX` or 10 digits)
/// using the official National Tax Service (국세청) 10-digit weighted checksum.
pub fn validate_korean_brn(input: &str) -> bool {
    let trimmed = input.trim();
    let digits: Vec<u32> = if trimmed.contains('-') {
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() != 3 || parts[0].len() != 3 || parts[1].len() != 2 || parts[2].len() != 5 {
            return false;
        }
        let mut out = Vec::with_capacity(10);
        for b in parts[0]
            .bytes()
            .chain(parts[1].bytes())
            .chain(parts[2].bytes())
        {
            if !b.is_ascii_digit() {
                return false;
            }
            out.push(u32::from(b - b'0'));
        }
        out
    } else if trimmed.len() == 10 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        trimmed.bytes().map(|b| u32::from(b - b'0')).collect()
    } else {
        return false;
    };

    if digits.len() != 10 || digits.iter().all(|&d| d == 0) {
        return false;
    }

    const WEIGHTS: [u32; 9] = [1, 3, 7, 1, 3, 7, 1, 3, 5];
    let mut sum: u32 = digits[0..9]
        .iter()
        .zip(WEIGHTS.iter())
        .map(|(&d, &w)| d * w)
        .sum();
    sum += (digits[8] * 5) / 10;

    let expected = (10 - (sum % 10)) % 10;
    digits[9] == expected
}

/// Validates a Korean phone number (mobile, Seoul `02`, regional area codes, `070`/`050X`/`080`,
/// or 8-digit representative numbers `15XX`/`16XX`/`18XX`).
pub fn validate_korean_phone(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return false;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'-' || b == b' ')
    {
        return false;
    }
    let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
    let len = digits.len();

    // Representative numbers: 15XX-XXXX, 16XX-XXXX, 18XX-XXXX (8 digits)
    if len == 8
        && (digits.starts_with("15") || digits.starts_with("16") || digits.starts_with("18"))
    {
        return true;
    }

    // Mobile: 010 (11 digits) or legacy 011/016/017/018/019 (10 or 11 digits)
    if digits.starts_with("010") {
        return len == 11;
    }
    if matches!(
        digits.get(0..3),
        Some("011" | "016" | "017" | "018" | "019")
    ) {
        return len == 10 || len == 11;
    }

    // Seoul 02: 9 or 10 digits
    if digits.starts_with("02") {
        return len == 9 || len == 10;
    }

    // Safe/virtual numbers 050X: 11 or 12 digits
    if digits.starts_with("050") {
        return len == 11 || len == 12;
    }

    // Regional area codes + VoIP (070) + toll-free (080): 10 or 11 digits
    if matches!(
        digits.get(0..3),
        Some(
            "031"
                | "032"
                | "033"
                | "041"
                | "042"
                | "043"
                | "044"
                | "051"
                | "052"
                | "053"
                | "054"
                | "055"
                | "061"
                | "062"
                | "063"
                | "064"
                | "070"
                | "080"
        )
    ) {
        return len == 10 || len == 11;
    }

    false
}

/// Validates a standard email address (non-empty local part, single `@`, valid domain & TLD).
pub fn validate_email(input: &str) -> bool {
    let s = input.trim();
    if s.is_empty() || s.len() > 254 || s.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if domain.contains('@') || local.is_empty() || local.len() > 64 || domain.is_empty() {
        return false;
    }
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return false;
    }
    let local_ok = local.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'_' | b'%' | b'+' | b'-' | b'!' | b'#' | b'$' | b'&' | b'\'' | b'*'
            )
    });
    if !local_ok {
        return false;
    }

    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    let tld = labels[labels.len() - 1];
    tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Validates a Korean 5-digit road-address postal code (`01000`–`63999`).
pub fn validate_postal_code5(input: &str) -> bool {
    let s = input.trim();
    if s.len() != 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let prefix: u32 = s[0..2].parse().unwrap_or(0);
    (1..=63).contains(&prefix)
}

// ── Calculated-Field Expression Parser & Topological DAG Evaluator ─────────

#[derive(Debug, Clone, PartialEq)]
enum CalcToken {
    Number(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    LParen,
    RParen,
    Comma,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

#[derive(Debug, Clone)]
enum CalcExpr {
    Number(f64),
    FieldRef(String),
    Unary {
        op: UnaryOp,
        expr: Box<CalcExpr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<CalcExpr>,
        right: Box<CalcExpr>,
    },
    Call {
        name: String,
        args: Vec<CalcExpr>,
    },
}

#[derive(Debug, Clone, Copy)]
enum UnaryOp {
    Neg,
    Pos,
}

#[derive(Debug, Clone, Copy)]
enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn tokenize_calc_expr(
    field: &str,
    src: &str,
) -> std::result::Result<Vec<CalcToken>, CalcGraphError> {
    let chars: Vec<char> = src.chars().collect();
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
                tokens.push(CalcToken::Plus);
                i += 1;
            }
            '-' => {
                tokens.push(CalcToken::Minus);
                i += 1;
            }
            '*' => {
                tokens.push(CalcToken::Star);
                i += 1;
            }
            '/' => {
                tokens.push(CalcToken::Slash);
                i += 1;
            }
            '%' => {
                tokens.push(CalcToken::Percent);
                i += 1;
            }
            '(' => {
                tokens.push(CalcToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(CalcToken::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(CalcToken::Comma);
                i += 1;
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(CalcToken::EqEq);
                    i += 2;
                } else {
                    return Err(CalcGraphError::ParseError {
                        field: field.to_string(),
                        message: "unexpected '='; use '==' for comparison".to_string(),
                    });
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(CalcToken::NotEq);
                    i += 2;
                } else {
                    return Err(CalcGraphError::ParseError {
                        field: field.to_string(),
                        message: "unexpected '!'".to_string(),
                    });
                }
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(CalcToken::LtEq);
                    i += 2;
                } else {
                    tokens.push(CalcToken::Lt);
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(CalcToken::GtEq);
                    i += 2;
                } else {
                    tokens.push(CalcToken::Gt);
                    i += 1;
                }
            }
            '[' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != ']' {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(CalcGraphError::ParseError {
                        field: field.to_string(),
                        message: "unterminated bracketed field reference '['".to_string(),
                    });
                }
                let name: String = chars[start..i].iter().collect();
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err(CalcGraphError::ParseError {
                        field: field.to_string(),
                        message: "empty bracketed field reference '[]'".to_string(),
                    });
                }
                tokens.push(CalcToken::Ident(trimmed.to_string()));
                i += 1;
            }
            c if c.is_ascii_digit() || c == '.' => {
                let start = i;
                let mut saw_dot = c == '.';
                i += 1;
                while i < chars.len() {
                    let cur = chars[i];
                    if cur.is_ascii_digit() {
                        i += 1;
                    } else if cur == '.' && !saw_dot {
                        saw_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                let num_str: String = chars[start..i].iter().collect();
                let val = num_str
                    .parse::<f64>()
                    .map_err(|_| CalcGraphError::ParseError {
                        field: field.to_string(),
                        message: format!("invalid number literal '{num_str}'"),
                    })?;
                tokens.push(CalcToken::Number(val));
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                i += 1;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                tokens.push(CalcToken::Ident(ident));
            }
            other => {
                return Err(CalcGraphError::ParseError {
                    field: field.to_string(),
                    message: format!("unexpected character '{other}'"),
                });
            }
        }
    }

    Ok(tokens)
}

struct CalcParser<'a> {
    field: &'a str,
    tokens: &'a [CalcToken],
    pos: usize,
}

impl<'a> CalcParser<'a> {
    fn peek(&self) -> Option<&CalcToken> {
        self.tokens.get(self.pos)
    }

    fn next_tok(&mut self) -> Option<&CalcToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_all(&mut self) -> std::result::Result<CalcExpr, CalcGraphError> {
        if self.tokens.is_empty() {
            return Err(CalcGraphError::ParseError {
                field: self.field.to_string(),
                message: "empty expression".to_string(),
            });
        }
        let expr = self.parse_comparison()?;
        if self.pos < self.tokens.len() {
            return Err(CalcGraphError::ParseError {
                field: self.field.to_string(),
                message: format!("unexpected trailing token {:?}", self.tokens[self.pos]),
            });
        }
        Ok(expr)
    }

    fn parse_comparison(&mut self) -> std::result::Result<CalcExpr, CalcGraphError> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek() {
                Some(CalcToken::EqEq) => BinaryOp::Eq,
                Some(CalcToken::NotEq) => BinaryOp::Ne,
                Some(CalcToken::Lt) => BinaryOp::Lt,
                Some(CalcToken::LtEq) => BinaryOp::Le,
                Some(CalcToken::Gt) => BinaryOp::Gt,
                Some(CalcToken::GtEq) => BinaryOp::Ge,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_additive()?;
            left = CalcExpr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> std::result::Result<CalcExpr, CalcGraphError> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(CalcToken::Plus) => BinaryOp::Add,
                Some(CalcToken::Minus) => BinaryOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_multiplicative()?;
            left = CalcExpr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> std::result::Result<CalcExpr, CalcGraphError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(CalcToken::Star) => BinaryOp::Mul,
                Some(CalcToken::Slash) => BinaryOp::Div,
                Some(CalcToken::Percent) => BinaryOp::Rem,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_unary()?;
            left = CalcExpr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> std::result::Result<CalcExpr, CalcGraphError> {
        match self.peek() {
            Some(CalcToken::Minus) => {
                self.pos += 1;
                let expr = self.parse_unary()?;
                Ok(CalcExpr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(expr),
                })
            }
            Some(CalcToken::Plus) => {
                self.pos += 1;
                let expr = self.parse_unary()?;
                Ok(CalcExpr::Unary {
                    op: UnaryOp::Pos,
                    expr: Box::new(expr),
                })
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> std::result::Result<CalcExpr, CalcGraphError> {
        match self.next_tok().cloned() {
            Some(CalcToken::Number(n)) => Ok(CalcExpr::Number(n)),
            Some(CalcToken::Ident(name)) => {
                if matches!(self.peek(), Some(CalcToken::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(CalcToken::RParen)) {
                        loop {
                            args.push(self.parse_comparison()?);
                            if matches!(self.peek(), Some(CalcToken::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.next_tok(), Some(CalcToken::RParen)) {
                        return Err(CalcGraphError::ParseError {
                            field: self.field.to_string(),
                            message: format!("expected ')' after arguments to '{name}'"),
                        });
                    }
                    Ok(CalcExpr::Call { name, args })
                } else {
                    Ok(CalcExpr::FieldRef(name))
                }
            }
            Some(CalcToken::LParen) => {
                let inner = self.parse_comparison()?;
                if !matches!(self.next_tok(), Some(CalcToken::RParen)) {
                    return Err(CalcGraphError::ParseError {
                        field: self.field.to_string(),
                        message: "expected closing ')'".to_string(),
                    });
                }
                Ok(inner)
            }
            other => Err(CalcGraphError::ParseError {
                field: self.field.to_string(),
                message: format!("unexpected token {other:?}"),
            }),
        }
    }
}

fn collect_dependencies(expr: &CalcExpr, out: &mut BTreeSet<String>) {
    match expr {
        CalcExpr::Number(_) => {}
        CalcExpr::FieldRef(name) => {
            out.insert(name.clone());
        }
        CalcExpr::Unary { expr, .. } => collect_dependencies(expr, out),
        CalcExpr::Binary { left, right, .. } => {
            collect_dependencies(left, out);
            collect_dependencies(right, out);
        }
        CalcExpr::Call { args, .. } => {
            for arg in args {
                collect_dependencies(arg, out);
            }
        }
    }
}

fn eval_calc_expr(
    field: &str,
    expr: &CalcExpr,
    env: &BTreeMap<String, f64>,
    runtime: &FormRuntime,
) -> std::result::Result<f64, CalcGraphError> {
    let val = match expr {
        CalcExpr::Number(n) => *n,
        CalcExpr::FieldRef(name) => env
            .get(name)
            .copied()
            .or_else(|| runtime.get_numeric_value(name))
            .unwrap_or(0.0),
        CalcExpr::Unary { op, expr } => {
            let v = eval_calc_expr(field, expr, env, runtime)?;
            match op {
                UnaryOp::Neg => -v,
                UnaryOp::Pos => v,
            }
        }
        CalcExpr::Binary { op, left, right } => {
            let l = eval_calc_expr(field, left, env, runtime)?;
            let r = eval_calc_expr(field, right, env, runtime)?;
            match op {
                BinaryOp::Add => l + r,
                BinaryOp::Sub => l - r,
                BinaryOp::Mul => l * r,
                BinaryOp::Div => {
                    if r == 0.0 {
                        return Err(CalcGraphError::DivisionByZero {
                            field: field.to_string(),
                        });
                    }
                    l / r
                }
                BinaryOp::Rem => {
                    if r == 0.0 {
                        return Err(CalcGraphError::DivisionByZero {
                            field: field.to_string(),
                        });
                    }
                    l % r
                }
                BinaryOp::Eq => {
                    if (l - r).abs() <= 1e-9 {
                        1.0
                    } else {
                        0.0
                    }
                }
                BinaryOp::Ne => {
                    if (l - r).abs() > 1e-9 {
                        1.0
                    } else {
                        0.0
                    }
                }
                BinaryOp::Lt => {
                    if l < r {
                        1.0
                    } else {
                        0.0
                    }
                }
                BinaryOp::Le => {
                    if l <= r {
                        1.0
                    } else {
                        0.0
                    }
                }
                BinaryOp::Gt => {
                    if l > r {
                        1.0
                    } else {
                        0.0
                    }
                }
                BinaryOp::Ge => {
                    if l >= r {
                        1.0
                    } else {
                        0.0
                    }
                }
            }
        }
        CalcExpr::Call { name, args } => {
            let upper = name.to_ascii_uppercase();
            if upper == "IF" {
                if args.len() != 3 {
                    return Err(CalcGraphError::InvalidArity {
                        field: field.to_string(),
                        name: name.clone(),
                        expected: "3".to_string(),
                        got: args.len(),
                    });
                }
                let cond = eval_calc_expr(field, &args[0], env, runtime)?;
                return if cond != 0.0 {
                    eval_calc_expr(field, &args[1], env, runtime)
                } else {
                    eval_calc_expr(field, &args[2], env, runtime)
                };
            }

            let mut evaluated = Vec::with_capacity(args.len());
            for a in args {
                evaluated.push(eval_calc_expr(field, a, env, runtime)?);
            }

            match upper.as_str() {
                "SUM" => evaluated.iter().sum(),
                "AVG" => {
                    if evaluated.is_empty() {
                        0.0
                    } else {
                        evaluated.iter().sum::<f64>() / (evaluated.len() as f64)
                    }
                }
                "MIN" => {
                    if evaluated.is_empty() {
                        return Err(CalcGraphError::InvalidArity {
                            field: field.to_string(),
                            name: name.clone(),
                            expected: ">= 1".to_string(),
                            got: 0,
                        });
                    }
                    evaluated.into_iter().fold(f64::INFINITY, f64::min)
                }
                "MAX" => {
                    if evaluated.is_empty() {
                        return Err(CalcGraphError::InvalidArity {
                            field: field.to_string(),
                            name: name.clone(),
                            expected: ">= 1".to_string(),
                            got: 0,
                        });
                    }
                    evaluated.into_iter().fold(f64::NEG_INFINITY, f64::max)
                }
                "ABS" => {
                    if evaluated.len() != 1 {
                        return Err(CalcGraphError::InvalidArity {
                            field: field.to_string(),
                            name: name.clone(),
                            expected: "1".to_string(),
                            got: evaluated.len(),
                        });
                    }
                    evaluated[0].abs()
                }
                "FLOOR" => {
                    if evaluated.len() != 1 {
                        return Err(CalcGraphError::InvalidArity {
                            field: field.to_string(),
                            name: name.clone(),
                            expected: "1".to_string(),
                            got: evaluated.len(),
                        });
                    }
                    evaluated[0].floor()
                }
                "CEIL" => {
                    if evaluated.len() != 1 {
                        return Err(CalcGraphError::InvalidArity {
                            field: field.to_string(),
                            name: name.clone(),
                            expected: "1".to_string(),
                            got: evaluated.len(),
                        });
                    }
                    evaluated[0].ceil()
                }
                "ROUND" => {
                    if evaluated.is_empty() || evaluated.len() > 2 {
                        return Err(CalcGraphError::InvalidArity {
                            field: field.to_string(),
                            name: name.clone(),
                            expected: "1 or 2".to_string(),
                            got: evaluated.len(),
                        });
                    }
                    let digits = evaluated.get(1).copied().unwrap_or(0.0).clamp(-6.0, 9.0) as i32;
                    let factor = 10f64.powi(digits);
                    (evaluated[0] * factor).round() / factor
                }
                _ => {
                    return Err(CalcGraphError::UnknownFunction {
                        field: field.to_string(),
                        name: name.clone(),
                    });
                }
            }
        }
    };

    if !val.is_finite() {
        return Err(CalcGraphError::NonFiniteResult {
            field: field.to_string(),
        });
    }
    Ok(if val == 0.0 { 0.0 } else { val })
}

/// Evaluates all [`CalculatedField`] definitions in deterministic topological order (Kahn's algorithm)
/// with full cycle detection, updating matching fields in `runtime`.
pub fn evaluate_calculated_fields(
    calcs: &[CalculatedField],
    runtime: &mut FormRuntime,
) -> std::result::Result<CalcReport, CalcGraphError> {
    if calcs.is_empty() {
        return Ok(CalcReport::default());
    }

    // Parse all formulas & collect dependency sets keyed by target_field.
    let mut parsed: BTreeMap<String, (&CalculatedField, CalcExpr, BTreeSet<String>)> =
        BTreeMap::new();
    for spec in calcs {
        let stripped = spec
            .expression
            .trim()
            .strip_prefix('=')
            .unwrap_or(&spec.expression);
        let tokens = tokenize_calc_expr(&spec.target_field, stripped)?;
        let mut parser = CalcParser {
            field: &spec.target_field,
            tokens: &tokens,
            pos: 0,
        };
        let ast = parser.parse_all()?;
        let mut deps = BTreeSet::new();
        collect_dependencies(&ast, &mut deps);
        // Immediate self-cycle guard.
        if deps.contains(&spec.target_field) {
            return Err(CalcGraphError::CycleDetected {
                cycle: vec![spec.target_field.clone(), spec.target_field.clone()],
            });
        }
        parsed.insert(spec.target_field.clone(), (spec, ast, deps));
    }

    // Build DAG edges (dep -> target) restricted to calculated nodes.
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for target in parsed.keys() {
        indegree.insert(target.clone(), 0);
        dependents.insert(target.clone(), Vec::new());
    }
    for (target, (_, _, deps)) in &parsed {
        for dep in deps {
            if parsed.contains_key(dep) {
                if let Some(deg) = indegree.get_mut(target) {
                    *deg += 1;
                }
                if let Some(children) = dependents.get_mut(dep) {
                    children.push(target.clone());
                }
            }
        }
    }

    // Deterministic Kahn's topological sort using BTreeSet as a sorted ready queue.
    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut order = Vec::with_capacity(parsed.len());

    while let Some(node) = ready.pop_first() {
        order.push(node.clone());
        if let Some(children) = dependents.get(&node) {
            for child in children {
                if let Some(deg) = indegree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
    }

    if order.len() != parsed.len() {
        let cycle = find_cycle_path(&parsed);
        return Err(CalcGraphError::CycleDetected { cycle });
    }

    // Evaluate in topological order & propagate results into both `env` and `runtime`.
    let mut env: BTreeMap<String, f64> = BTreeMap::new();
    for target in &order {
        let (spec, ast, _) = &parsed[target];
        let val = eval_calc_expr(target, ast, &env, runtime)?;
        env.insert(target.clone(), val);
        if runtime.field(target).is_some() {
            let formatted = format_calc_number(val, spec.precision);
            let _ = runtime.set_calculated_value(target, &spec.expression, formatted);
        }
    }

    Ok(CalcReport {
        evaluated_order: order,
        values: env,
    })
}

fn find_cycle_path(
    parsed: &BTreeMap<String, (&CalculatedField, CalcExpr, BTreeSet<String>)>,
) -> Vec<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        White,
        Gray,
        Black,
    }

    fn dfs(
        node: &str,
        parsed: &BTreeMap<String, (&CalculatedField, CalcExpr, BTreeSet<String>)>,
        colors: &mut BTreeMap<String, Color>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        colors.insert(node.to_string(), Color::Gray);
        stack.push(node.to_string());
        if let Some((_, _, deps)) = parsed.get(node) {
            for dep in deps {
                if !parsed.contains_key(dep) {
                    continue;
                }
                match colors.get(dep).copied().unwrap_or(Color::White) {
                    Color::Gray => {
                        let start = stack.iter().position(|n| n == dep).unwrap_or(0);
                        let mut cycle = stack[start..].to_vec();
                        cycle.push(dep.clone());
                        return Some(cycle);
                    }
                    Color::White => {
                        if let Some(found) = dfs(dep, parsed, colors, stack) {
                            return Some(found);
                        }
                    }
                    Color::Black => {}
                }
            }
        }
        stack.pop();
        colors.insert(node.to_string(), Color::Black);
        None
    }

    let mut colors = BTreeMap::new();
    let mut stack = Vec::new();
    for node in parsed.keys() {
        if colors.get(node).copied().unwrap_or(Color::White) == Color::White
            && let Some(cycle) = dfs(node, parsed, &mut colors, &mut stack)
        {
            return cycle;
        }
    }
    parsed.keys().cloned().collect()
}

/// Formats a calculated numeric value cleanly without `-0` artifacts or float noise.
pub fn format_calc_number(val: f64, precision: Option<usize>) -> String {
    let clean = if val.abs() < 1e-12 { 0.0 } else { val };
    if let Some(prec) = precision {
        return format!("{clean:.prec$}");
    }
    if clean.abs() < 1e9 {
        // Trim harmless IEEE-754 representation tails (e.g. `100.0 * 1.1 = 110.00000000000001`).
        let rounded = (clean * 1e6).round() / 1e6;
        if rounded.fract().abs() < 1e-9 {
            return format!("{}", rounded.round() as i64);
        }
        let s = format!("{rounded:.6}");
        return s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if clean.abs() < 1e15 && clean.fract().abs() < 1e-6 {
        return format!("{}", clean.round() as i64);
    }
    format!("{clean}")
}
