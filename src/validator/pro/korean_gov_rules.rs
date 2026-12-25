//! Korean Official Public Document (`공문서`) Ruleset (`korean_gov_rules`).
//!
//! Validates compliance with *행정업무의 운영 및 혁신에 관한 규정* and its 시행규칙:
//! - `KGOV-001`: A4 standard paper (`210mm × 297mm`) compliance.
//! - `KGOV-002`: Official standard margins (위 30mm / 아래 15mm / 왼 20mm / 오른 15mm) tolerance check.
//! - `KGOV-003`: 8-level Korean official item hierarchy (`1.` → `가.` → `1)` → `가)` → `(1)` → `(가)` → `①` → `㉮`)
//!   illegal level-jump detection (e.g. `1.` → `1)` skipping `가.`).
//! - `KGOV-004`: Item sequence integrity (duplicate or out-of-order / skipped item numbers).
//! - `KGOV-005`: Official date notation (`2026. 12. 21.` with trailing dot and no leading zeros).
//! - `KGOV-006`: Official end-mark (`끝.`) presence, spelling, and trailing placement check.
//! - `KGOV-007`: Issuing agency header / sender signature & `제목` / `DocumentSummary.title` consistency.
//!
//! 100% pure-Rust and WASM-safe.

use crate::model::Document;
use crate::validator::{Severity, ValidationFinding};
use serde::{Deserialize, Serialize};

/// Official Korean public document margin targets in millimeters
/// (*행정업무의 운영 및 혁신에 관한 규정 시행규칙*).
pub const OFFICIAL_MARGIN_TOP_MM: f64 = 30.0;
pub const OFFICIAL_MARGIN_BOTTOM_MM: f64 = 15.0;
pub const OFFICIAL_MARGIN_LEFT_MM: f64 = 20.0;
pub const OFFICIAL_MARGIN_RIGHT_MM: f64 = 15.0;

pub const A4_WIDTH_MM: f64 = 210.0;
pub const A4_HEIGHT_MM: f64 = 297.0;

/// 14 primary Korean Ganada item syllables (`가` through `하`).
pub const GANADA_SYLLABLES: &[char] = &[
    '가', '나', '다', '라', '마', '바', '사', '아', '자', '차', '카', '타', '파', '하',
];

/// Extended Ganada syllables (`거` through `허`) used if a list exceeds 14 items.
const EXTENDED_GANADA_SYLLABLES: &[char] = &[
    '거', '너', '더', '러', '머', '버', '서', '어', '저', '처', '커', '터', '퍼', '허',
];

/// Circled Korean Ganada syllables (`㉮`..`㉻`, `U+326E..=U+327B`).
pub const CIRCLED_GANADA: &[char] = &[
    '㉮', '㉯', '㉰', '㉱', '㉲', '㉳', '㉴', '㉵', '㉶', '㉷', '㉸', '㉹', '㉺', '㉻',
];

/// Configurable tolerance & enforcement flags for Korean official document auditing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KoreanGovConfig {
    /// Allowed deviation from A4 paper dimensions (`210mm x 297mm`), in mm (default `2.0`).
    pub paper_tolerance_mm: f64,
    /// Allowed deviation from official margins (위 30 / 아래 15 / 왼 20 / 오른 15), in mm (default `2.0`).
    pub margin_tolerance_mm: f64,
    /// Whether A4 landscape is permitted in addition to A4 portrait (default `false` for main 공문서).
    pub allow_landscape: bool,
    /// Enforce presence of official end-mark `끝.` (default `true`).
    pub require_end_mark: bool,
    /// Enforce presence of at least one official date (`YYYY. M. D.`) (default `false` — validates all detected dates).
    pub require_official_date: bool,
    /// Enforce agency header / title consistency checks (default `true`).
    pub check_agency_and_title: bool,
}

impl Default for KoreanGovConfig {
    fn default() -> Self {
        Self {
            paper_tolerance_mm: 2.0,
            margin_tolerance_mm: 2.0,
            allow_landscape: false,
            require_end_mark: true,
            require_official_date: false,
            check_agency_and_title: true,
        }
    }
}

/// The 8 official Korean public-document item hierarchy levels
/// (*행정업무의 운영 및 혁신에 관한 규정 시행규칙* 제2조).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum KoreanItemLevel {
    /// Level 1: `1.`, `2.`, `3.`, ...
    Level1Dot = 1,
    /// Level 2: `가.`, `나.`, `다.`, ...
    Level2GanadaDot = 2,
    /// Level 3: `1)`, `2)`, `3)`, ...
    Level3Paren = 3,
    /// Level 4: `가)`, `나)`, `다)`, ...
    Level4GanadaParen = 4,
    /// Level 5: `(1)`, `(2)`, `(3)`, ...
    Level5EnclosedNum = 5,
    /// Level 6: `(가)`, `(나)`, `(다)`, ...
    Level6EnclosedGanada = 6,
    /// Level 7: `①`, `②`, `③`, ...
    Level7CircledNum = 7,
    /// Level 8: `㉮`, `㉯`, `㉰`, ...
    Level8CircledGanada = 8,
}

impl KoreanItemLevel {
    pub const fn depth(self) -> usize {
        self as usize
    }

    pub const fn from_depth(depth: usize) -> Option<Self> {
        match depth {
            1 => Some(Self::Level1Dot),
            2 => Some(Self::Level2GanadaDot),
            3 => Some(Self::Level3Paren),
            4 => Some(Self::Level4GanadaParen),
            5 => Some(Self::Level5EnclosedNum),
            6 => Some(Self::Level6EnclosedGanada),
            7 => Some(Self::Level7CircledNum),
            8 => Some(Self::Level8CircledGanada),
            _ => None,
        }
    }

    pub const fn example_marker(self) -> &'static str {
        match self {
            Self::Level1Dot => "1.",
            Self::Level2GanadaDot => "가.",
            Self::Level3Paren => "1)",
            Self::Level4GanadaParen => "가)",
            Self::Level5EnclosedNum => "(1)",
            Self::Level6EnclosedGanada => "(가)",
            Self::Level7CircledNum => "①",
            Self::Level8CircledGanada => "㉮",
        }
    }
}

/// Parsed Korean official list-item marker extracted from the start of a paragraph/line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedItemMarker {
    pub level: KoreanItemLevel,
    /// 1-based ordinal within the level (`1` for `1.`/`가.`/`①`/`㉮`, `2` for `2.`/`나.`/`②`/`㉯`, ...).
    pub ordinal: u32,
    pub raw_marker: String,
    pub body: String,
}

/// Classification of a date string found in document text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateFormatIssue {
    Valid,
    MissingTrailingDot,
    LeadingZeroInMonthOrDay,
    MissingSpacesAfterDots,
    NonOfficialSeparator,
    KoreanUnitNotation,
    InvalidCalendarDate,
}

/// Audited date occurrence discovered in a paragraph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateAuditEntry {
    pub location: String,
    pub raw: String,
    pub issue: DateFormatIssue,
    pub suggested: Option<String>,
}

/// Summary of official end-mark (`끝.`) audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndMarkStatus {
    pub found: bool,
    pub location: Option<String>,
    pub properly_placed: bool,
    pub missing_period: bool,
    pub duplicate_count: usize,
}

/// Detailed report produced by [`validate_korean_gov_rules`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KoreanGovReport {
    pub compliant: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub items_parsed: Vec<(String, ParsedItemMarker)>,
    pub dates_audited: Vec<DateAuditEntry>,
    pub end_mark: EndMarkStatus,
    pub detected_agency_header: Option<String>,
    pub detected_body_title: Option<String>,
    pub findings: Vec<ValidationFinding>,
}

impl KoreanGovReport {
    pub fn has_rule(&self, rule_id: &str) -> bool {
        self.findings.iter().any(|f| f.rule_id == rule_id)
    }
}

/// Runs the full Korean Official Public Document ruleset and returns a structured [`KoreanGovReport`].
pub fn validate_korean_gov_rules(doc: &Document, config: &KoreanGovConfig) -> KoreanGovReport {
    let mut findings = Vec::new();
    let mut items_parsed = Vec::new();
    let mut dates_audited = Vec::new();

    // 1. Paper & margin checks (KGOV-001, KGOV-002)
    check_paper_and_margins(doc, config, &mut findings);

    // Collect flattened body paragraphs across sections.
    let mut body_lines: Vec<(String, String)> = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let txt = para.plain_text();
            body_lines.push((format!("s{s_idx}:pi={p_idx}"), txt));
        }
    }

    // 2. 8-level item hierarchy check (KGOV-003, KGOV-004)
    validate_item_hierarchy(&body_lines, &mut items_parsed, &mut findings);

    // 3. Official date format check (KGOV-005)
    check_official_dates(&body_lines, config, &mut dates_audited, &mut findings);

    // 4. Official end-mark (`끝.`) check (KGOV-006)
    let end_mark = check_end_mark(&body_lines, config, &mut findings);

    // 5. Agency header & title consistency check (KGOV-007)
    let (detected_agency_header, detected_body_title) = if config.check_agency_and_title {
        check_agency_and_title(doc, &body_lines, &mut findings)
    } else {
        (None, None)
    };

    let error_count = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warning_count = findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .count();

    KoreanGovReport {
        compliant: error_count == 0,
        error_count,
        warning_count,
        items_parsed,
        dates_audited,
        end_mark,
        detected_agency_header,
        detected_body_title,
        findings,
    }
}

/// Runs the Korean Official Public Document ruleset and appends findings into `findings`.
pub fn run_korean_gov_rules(
    doc: &Document,
    config: &KoreanGovConfig,
    findings: &mut Vec<ValidationFinding>,
) {
    let report = validate_korean_gov_rules(doc, config);
    findings.extend(report.findings);
}

// ============================================================================
// 1. Paper & Official Margins (`KGOV-001`, `KGOV-002`)
// ============================================================================

fn check_paper_and_margins(
    doc: &Document,
    config: &KoreanGovConfig,
    findings: &mut Vec<ValidationFinding>,
) {
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        let loc = format!("s{s_idx}:pageDef");
        let pd = &sec.page_def;
        let w_mm = pd.effective_width().to_mm();
        let h_mm = pd.effective_height().to_mm();

        let is_a4_portrait = (w_mm - A4_WIDTH_MM).abs() <= config.paper_tolerance_mm
            && (h_mm - A4_HEIGHT_MM).abs() <= config.paper_tolerance_mm;
        let is_a4_landscape = (w_mm - A4_HEIGHT_MM).abs() <= config.paper_tolerance_mm
            && (h_mm - A4_WIDTH_MM).abs() <= config.paper_tolerance_mm;

        if !is_a4_portrait && !(config.allow_landscape && is_a4_landscape) {
            findings.push(ValidationFinding::new(
                "KGOV-001",
                Severity::Error,
                &loc,
                format!(
                    "Paper size ({w_mm:.1}mm x {h_mm:.1}mm) does not conform to Korean official A4 portrait ({A4_WIDTH_MM:.0}mm x {A4_HEIGHT_MM:.0}mm ±{:.1}mm)",
                    config.paper_tolerance_mm
                ),
                Some("Set section page dimensions to A4 portrait (210mm x 297mm)".to_string()),
            ));
        }

        let m = &pd.margins;
        let checks = [
            ("위쪽(top)", m.top.to_mm(), OFFICIAL_MARGIN_TOP_MM),
            (
                "아래쪽(bottom)",
                m.bottom.to_mm(),
                OFFICIAL_MARGIN_BOTTOM_MM,
            ),
            ("왼쪽(left)", m.left.to_mm(), OFFICIAL_MARGIN_LEFT_MM),
            ("오른쪽(right)", m.right.to_mm(), OFFICIAL_MARGIN_RIGHT_MM),
        ];

        for (label, actual, expected) in checks {
            if (actual - expected).abs() > config.margin_tolerance_mm {
                findings.push(ValidationFinding::new(
                    "KGOV-002",
                    Severity::Warning,
                    &loc,
                    format!(
                        "Official margin {label} is {actual:.1}mm (standard: {expected:.0}mm ±{:.1}mm)",
                        config.margin_tolerance_mm
                    ),
                    Some(format!(
                        "Adjust {label} margin to {expected:.0}mm per 행정업무의 운영 및 혁신에 관한 규정"
                    )),
                ));
            }
        }
    }
}

// ============================================================================
// 2. 8-Level Korean Official Item Hierarchy (`KGOV-003`, `KGOV-004`)
// ============================================================================

fn ganada_ordinal(ch: char) -> Option<u32> {
    if let Some(pos) = GANADA_SYLLABLES.iter().position(|&c| c == ch) {
        return Some((pos + 1) as u32);
    }
    if let Some(pos) = EXTENDED_GANADA_SYLLABLES.iter().position(|&c| c == ch) {
        return Some((GANADA_SYLLABLES.len() + pos + 1) as u32);
    }
    None
}

fn circled_number_ordinal(ch: char) -> Option<u32> {
    let cp = ch as u32;
    if (0x2460..=0x2473).contains(&cp) {
        Some(cp - 0x2460 + 1)
    } else {
        None
    }
}

fn circled_ganada_ordinal(ch: char) -> Option<u32> {
    CIRCLED_GANADA
        .iter()
        .position(|&c| c == ch)
        .map(|p| (p + 1) as u32)
}

/// Parses a Korean official 8-level item marker from the start of a trimmed line:
/// `1.` → `가.` → `1)` → `가)` → `(1)` → `(가)` → `①` → `㉮`.
pub fn parse_korean_item_marker(line: &str) -> Option<ParsedItemMarker> {
    let trimmed = line.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{3000}');
    if trimmed.is_empty() {
        return None;
    }

    // Do not misparse an official date (`2026. 12. 21.`) as a Level 1 item (`2026.`).
    if starts_with_date_like_prefix(trimmed) {
        return None;
    }

    let mut chars = trimmed.chars();
    let first = chars.next()?;

    // Level 7: Circled numbers ①..⑳
    if let Some(ord) = circled_number_ordinal(first) {
        let rest = chars.as_str().trim_start();
        return Some(ParsedItemMarker {
            level: KoreanItemLevel::Level7CircledNum,
            ordinal: ord,
            raw_marker: first.to_string(),
            body: rest.to_string(),
        });
    }

    // Level 8: Circled Ganada ㉮..㉻
    if let Some(ord) = circled_ganada_ordinal(first) {
        let rest = chars.as_str().trim_start();
        return Some(ParsedItemMarker {
            level: KoreanItemLevel::Level8CircledGanada,
            ordinal: ord,
            raw_marker: first.to_string(),
            body: rest.to_string(),
        });
    }

    // Level 5 `(1)` or Level 6 `(가)`
    if first == '('
        && let Some(close_idx) = trimmed.find(')')
    {
        let inner = &trimmed[1..close_idx];
        let after = &trimmed[close_idx + 1..];
        let after_ok = after.is_empty()
            || after.starts_with(|c: char| c.is_whitespace() || !c.is_ascii_alphanumeric());
        if after_ok && !inner.is_empty() {
            if inner.bytes().all(|b| b.is_ascii_digit())
                && inner.len() <= 3
                && let Ok(ord) = inner.parse::<u32>()
                && ord >= 1
            {
                return Some(ParsedItemMarker {
                    level: KoreanItemLevel::Level5EnclosedNum,
                    ordinal: ord,
                    raw_marker: format!("({inner})"),
                    body: after.trim_start().to_string(),
                });
            }
            let mut inner_chars = inner.chars();
            if let (Some(ch), None) = (inner_chars.next(), inner_chars.next())
                && let Some(ord) = ganada_ordinal(ch)
            {
                return Some(ParsedItemMarker {
                    level: KoreanItemLevel::Level6EnclosedGanada,
                    ordinal: ord,
                    raw_marker: format!("({ch})"),
                    body: after.trim_start().to_string(),
                });
            }
        }
    }

    // Level 2 `가.` or Level 4 `가)`
    if let Some(ord) = ganada_ordinal(first) {
        let rest = chars.as_str();
        if let Some(after_dot) = rest.strip_prefix('.') {
            if after_dot.is_empty() || after_dot.starts_with(char::is_whitespace) {
                return Some(ParsedItemMarker {
                    level: KoreanItemLevel::Level2GanadaDot,
                    ordinal: ord,
                    raw_marker: format!("{first}."),
                    body: after_dot.trim_start().to_string(),
                });
            }
        } else if let Some(after_paren) = rest.strip_prefix(')')
            && (after_paren.is_empty() || after_paren.starts_with(char::is_whitespace))
        {
            return Some(ParsedItemMarker {
                level: KoreanItemLevel::Level4GanadaParen,
                ordinal: ord,
                raw_marker: format!("{first})"),
                body: after_paren.trim_start().to_string(),
            });
        }
    }

    // Level 1 `1.` or Level 3 `1)`
    if first.is_ascii_digit() {
        let digit_end = trimmed
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(trimmed.len());
        let num_str = &trimmed[..digit_end];
        let rest = &trimmed[digit_end..];
        if !num_str.is_empty()
            && num_str.len() <= 3
            && let Ok(ord) = num_str.parse::<u32>()
            && ord >= 1
        {
            if let Some(after_dot) = rest.strip_prefix('.') {
                // Reject decimal numbers like "3.14" or "1.2.3".
                let next_is_digit = after_dot.chars().next().is_some_and(|c| c.is_ascii_digit());
                if !next_is_digit
                    && (after_dot.is_empty() || after_dot.starts_with(char::is_whitespace))
                {
                    return Some(ParsedItemMarker {
                        level: KoreanItemLevel::Level1Dot,
                        ordinal: ord,
                        raw_marker: format!("{num_str}."),
                        body: after_dot.trim_start().to_string(),
                    });
                }
            } else if let Some(after_paren) = rest.strip_prefix(')')
                && (after_paren.is_empty() || after_paren.starts_with(char::is_whitespace))
            {
                return Some(ParsedItemMarker {
                    level: KoreanItemLevel::Level3Paren,
                    ordinal: ord,
                    raw_marker: format!("{num_str})"),
                    body: after_paren.trim_start().to_string(),
                });
            }
        }
    }

    None
}

fn starts_with_date_like_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 8 && bytes[0..4].iter().all(|b| b.is_ascii_digit()) && bytes[4] == b'.'
}

fn validate_item_hierarchy(
    lines: &[(String, String)],
    parsed_out: &mut Vec<(String, ParsedItemMarker)>,
    findings: &mut Vec<ValidationFinding>,
) {
    // Track last seen ordinal for each of the 8 levels (0-indexed: 0..8).
    let mut level_ordinals: [Option<u32>; 8] = [None; 8];
    let mut active_depth: usize = 0;

    for (loc, raw_text) in lines {
        for subline in raw_text.lines() {
            let Some(item) = parse_korean_item_marker(subline) else {
                continue;
            };
            let depth = item.level.depth(); // 1..=8
            let idx = depth - 1;

            // Check illegal level jump (KGOV-003).
            if active_depth == 0 {
                if depth > 1 {
                    let skipped = describe_skipped_levels(1, depth);
                    findings.push(ValidationFinding::new(
                        "KGOV-003",
                        Severity::Error,
                        loc,
                        format!(
                            "Illegal Korean item hierarchy start at level {depth} ({}) without preceding parent level(s): {skipped}",
                            item.raw_marker
                        ),
                        Some("Begin official document item numbering at level 1 ('1.')".to_string()),
                    ));
                }
            } else if depth > active_depth + 1 {
                let prev_marker = KoreanItemLevel::from_depth(active_depth)
                    .map(|l| l.example_marker())
                    .unwrap_or("?");
                let skipped = describe_skipped_levels(active_depth + 1, depth);
                findings.push(ValidationFinding::new(
                    "KGOV-003",
                    Severity::Error,
                    loc,
                    format!(
                        "Illegal Korean item hierarchy jump from level {active_depth} ({prev_marker}) directly to level {depth} ({}), skipping {skipped}",
                        item.raw_marker
                    ),
                    Some(format!(
                        "Insert intermediate level {} ({}) before using {}",
                        active_depth + 1,
                        KoreanItemLevel::from_depth(active_depth + 1)
                            .map(|l| l.example_marker())
                            .unwrap_or(""),
                        item.raw_marker
                    )),
                ));
            }

            // Clear all deeper levels below `depth`.
            for slot in level_ordinals.iter_mut().skip(depth) {
                *slot = None;
            }

            // Check sequence / duplicate / out-of-order ordinal at this level (KGOV-004).
            match level_ordinals[idx] {
                None => {
                    if item.ordinal != 1 {
                        findings.push(ValidationFinding::new(
                            "KGOV-004",
                            Severity::Error,
                            loc,
                            format!(
                                "Out-of-order item number at level {depth}: started with '{}' (ordinal {}) instead of 1 ({})",
                                item.raw_marker,
                                item.ordinal,
                                item.level.example_marker()
                            ),
                            Some(format!(
                                "Start level {depth} numbering at '{}'",
                                item.level.example_marker()
                            )),
                        ));
                    }
                }
                Some(prev_ord) => {
                    if item.ordinal == prev_ord {
                        findings.push(ValidationFinding::new(
                            "KGOV-004",
                            Severity::Error,
                            loc,
                            format!(
                                "Duplicate item number '{}' (ordinal {}) repeated consecutively at level {depth}",
                                item.raw_marker, item.ordinal
                            ),
                            Some(format!(
                                "Increment item ordinal to {} at level {depth}",
                                prev_ord + 1
                            )),
                        ));
                    } else if item.ordinal < prev_ord {
                        findings.push(ValidationFinding::new(
                            "KGOV-004",
                            Severity::Error,
                            loc,
                            format!(
                                "Out-of-order decreasing item number '{}' (ordinal {} after {}) at level {depth}",
                                item.raw_marker, item.ordinal, prev_ord
                            ),
                            Some(format!(
                                "Use sequential ordinal {} after {} at level {depth}",
                                prev_ord + 1,
                                prev_ord
                            )),
                        ));
                    } else if item.ordinal > prev_ord + 1 {
                        findings.push(ValidationFinding::new(
                            "KGOV-004",
                            Severity::Error,
                            loc,
                            format!(
                                "Skipped item number at level {depth}: '{}' (ordinal {}) jumped from ordinal {prev_ord}",
                                item.raw_marker, item.ordinal
                            ),
                            Some(format!(
                                "Renumber consecutively starting from ordinal {}",
                                prev_ord + 1
                            )),
                        ));
                    }
                }
            }

            level_ordinals[idx] = Some(item.ordinal);
            active_depth = depth;
            parsed_out.push((loc.clone(), item));
        }
    }
}

fn describe_skipped_levels(from_depth: usize, to_depth: usize) -> String {
    let mut parts = Vec::new();
    for d in from_depth..to_depth {
        if let Some(lvl) = KoreanItemLevel::from_depth(d) {
            parts.push(format!("level {d} ({})", lvl.example_marker()));
        }
    }
    parts.join(", ")
}

// ============================================================================
// 3. Official Korean Date Format (`KGOV-005`)
// ============================================================================

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u32, month: u32) -> u32 {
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

fn is_valid_calendar_date(year: u32, month: u32, day: u32) -> bool {
    (1900..=2100).contains(&year)
        && (1..=12).contains(&month)
        && day >= 1
        && day <= days_in_month(year, month)
}

/// Returns `true` if `s` is an exact Korean official public document date (`YYYY. M. D.`)
/// with trailing dot, single spaces after the first two dots, no leading zeros on month/day,
/// and a valid calendar date.
pub fn is_valid_official_korean_date(s: &str) -> bool {
    let t = s.trim();
    let Some(without_trailing) = t.strip_suffix('.') else {
        return false;
    };
    let parts: Vec<&str> = without_trailing.split(". ").collect();
    if parts.len() != 3 {
        return false;
    }
    let (y_s, m_s, d_s) = (parts[0], parts[1], parts[2]);
    if y_s.len() != 4 || !y_s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if m_s.is_empty()
        || m_s.len() > 2
        || m_s.starts_with('0')
        || !m_s.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    if d_s.is_empty()
        || d_s.len() > 2
        || d_s.starts_with('0')
        || !d_s.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let Ok(y) = y_s.parse::<u32>() else {
        return false;
    };
    let Ok(m) = m_s.parse::<u32>() else {
        return false;
    };
    let Ok(d) = d_s.parse::<u32>() else {
        return false;
    };
    is_valid_calendar_date(y, m, d)
}

/// Scans `text` for date-like expressions (`YYYY. M. D.`, `YYYY.MM.DD`, `YYYY-MM-DD`,
/// `YYYY/MM/DD`, `YYYY년 M월 D일`) and audits each against Korean official date notation.
pub fn audit_korean_dates_in_text(location: &str, text: &str) -> Vec<DateAuditEntry> {
    let mut results = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i + 4 <= len {
        // Look for a 4-digit year starting on a non-digit boundary.
        let prev_is_digit = i > 0 && bytes[i - 1].is_ascii_digit();
        if !prev_is_digit && bytes[i..i + 4].iter().all(|b| b.is_ascii_digit()) {
            let y_str = &text[i..i + 4];
            if let Ok(year) = y_str.parse::<u32>()
                && (1900..=2100).contains(&year)
                && let Some((end_idx, entry)) = try_parse_date_at(location, text, i, year)
            {
                results.push(entry);
                i = end_idx;
                continue;
            }
        }
        // Advance to next UTF-8 char boundary.
        let ch_len = text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        i += ch_len;
    }

    results
}

fn try_parse_date_at(
    location: &str,
    text: &str,
    start: usize,
    year: u32,
) -> Option<(usize, DateAuditEntry)> {
    let rest = &text[start + 4..];

    // Pattern A: Korean unit notation `YYYY년 M월 D일`
    if let Some(after_yr) = rest.strip_prefix('년') {
        let after_yr_ws = after_yr.trim_start();
        let m_digits = take_ascii_digits(after_yr_ws, 2);
        if !m_digits.is_empty()
            && let Some(after_mo) = after_yr_ws[m_digits.len()..].strip_prefix('월')
        {
            let after_mo_ws = after_mo.trim_start();
            let d_digits = take_ascii_digits(after_mo_ws, 2);
            if !d_digits.is_empty()
                && after_mo_ws[d_digits.len()..].starts_with('일')
                && let (Ok(m), Ok(d)) = (m_digits.parse::<u32>(), d_digits.parse::<u32>())
            {
                let consumed =
                    (text.len() - after_mo_ws.len()) - start + d_digits.len() + '일'.len_utf8();
                let raw = text[start..start + consumed].to_string();
                let (issue, suggested) = if is_valid_calendar_date(year, m, d) {
                    (
                        DateFormatIssue::KoreanUnitNotation,
                        Some(format!("{year}. {m}. {d}.")),
                    )
                } else {
                    (DateFormatIssue::InvalidCalendarDate, None)
                };
                return Some((
                    start + consumed,
                    DateAuditEntry {
                        location: location.to_string(),
                        raw,
                        issue,
                        suggested,
                    },
                ));
            }
        }
    }

    // Pattern B: Dot / Hyphen / Slash separated dates
    let first_sep = rest.as_bytes().first().copied()?;
    if first_sep != b'.' && first_sep != b'-' && first_sep != b'/' {
        return None;
    }

    let mut pos = start + 5; // right after first separator
    let sp1_start = pos;
    while pos < text.len() && text.as_bytes()[pos] == b' ' {
        pos += 1;
    }
    let sp1_len = pos - sp1_start;

    let m_digits = take_ascii_digits(&text[pos..], 2);
    if m_digits.is_empty() {
        return None;
    }
    pos += m_digits.len();

    if pos >= text.len() || text.as_bytes()[pos] != first_sep {
        return None;
    }
    pos += 1;

    let sp2_start = pos;
    while pos < text.len() && text.as_bytes()[pos] == b' ' {
        pos += 1;
    }
    let sp2_len = pos - sp2_start;

    let d_digits = take_ascii_digits(&text[pos..], 2);
    if d_digits.is_empty() {
        return None;
    }
    pos += d_digits.len();

    // Ensure the day isn't immediately followed by another digit (e.g. phone/serial numbers).
    if pos < text.len() && text.as_bytes()[pos].is_ascii_digit() {
        return None;
    }

    let has_trailing_dot = first_sep == b'.' && pos < text.len() && text.as_bytes()[pos] == b'.';
    if has_trailing_dot {
        pos += 1;
    }

    let (Ok(m), Ok(d)) = (m_digits.parse::<u32>(), d_digits.parse::<u32>()) else {
        return None;
    };

    let raw = text[start..pos].to_string();
    if !is_valid_calendar_date(year, m, d) {
        return Some((
            pos,
            DateAuditEntry {
                location: location.to_string(),
                raw,
                issue: DateFormatIssue::InvalidCalendarDate,
                suggested: None,
            },
        ));
    }

    let canonical = format!("{year}. {m}. {d}.");
    let issue = if first_sep != b'.' {
        DateFormatIssue::NonOfficialSeparator
    } else if !has_trailing_dot {
        DateFormatIssue::MissingTrailingDot
    } else if m_digits.starts_with('0') || d_digits.starts_with('0') {
        DateFormatIssue::LeadingZeroInMonthOrDay
    } else if sp1_len != 1 || sp2_len != 1 {
        DateFormatIssue::MissingSpacesAfterDots
    } else {
        DateFormatIssue::Valid
    };

    let suggested = if issue == DateFormatIssue::Valid {
        None
    } else {
        Some(canonical)
    };

    Some((
        pos,
        DateAuditEntry {
            location: location.to_string(),
            raw,
            issue,
            suggested,
        },
    ))
}

fn take_ascii_digits(s: &str, max_len: usize) -> &str {
    let mut n = 0usize;
    for &b in s.as_bytes() {
        if b.is_ascii_digit() && n < max_len {
            n += 1;
        } else {
            break;
        }
    }
    &s[..n]
}

fn check_official_dates(
    lines: &[(String, String)],
    config: &KoreanGovConfig,
    dates_out: &mut Vec<DateAuditEntry>,
    findings: &mut Vec<ValidationFinding>,
) {
    for (loc, text) in lines {
        for entry in audit_korean_dates_in_text(loc, text) {
            match entry.issue {
                DateFormatIssue::Valid => {}
                DateFormatIssue::MissingTrailingDot => {
                    findings.push(ValidationFinding::new(
                        "KGOV-005",
                        Severity::Error,
                        &entry.location,
                        format!(
                            "Official date {:?} is missing the required trailing period",
                            entry.raw
                        ),
                        entry
                            .suggested
                            .as_ref()
                            .map(|s| format!("Format date as '{s}' (with trailing dot)")),
                    ));
                }
                DateFormatIssue::LeadingZeroInMonthOrDay => {
                    findings.push(ValidationFinding::new(
                        "KGOV-005",
                        Severity::Warning,
                        &entry.location,
                        format!(
                            "Official date {:?} uses leading zero(s) in month/day",
                            entry.raw
                        ),
                        entry
                            .suggested
                            .as_ref()
                            .map(|s| format!("Omit leading zeros per 공문서 규정: '{s}'")),
                    ));
                }
                DateFormatIssue::MissingSpacesAfterDots => {
                    findings.push(ValidationFinding::new(
                        "KGOV-005",
                        Severity::Warning,
                        &entry.location,
                        format!(
                            "Official date {:?} should include a single space after year and month periods",
                            entry.raw
                        ),
                        entry
                            .suggested
                            .as_ref()
                            .map(|s| format!("Format date as '{s}'")),
                    ));
                }
                DateFormatIssue::NonOfficialSeparator => {
                    findings.push(ValidationFinding::new(
                        "KGOV-005",
                        Severity::Warning,
                        &entry.location,
                        format!(
                            "Date {:?} uses non-official separator ('-' or '/') instead of periods",
                            entry.raw
                        ),
                        entry
                            .suggested
                            .as_ref()
                            .map(|s| format!("Use official Korean date format '{s}'")),
                    ));
                }
                DateFormatIssue::KoreanUnitNotation => {
                    findings.push(ValidationFinding::new(
                        "KGOV-005",
                        Severity::Warning,
                        &entry.location,
                        format!(
                            "Date {:?} uses '년/월/일' notation instead of official dotted date format",
                            entry.raw
                        ),
                        entry
                            .suggested
                            .as_ref()
                            .map(|s| format!("Use official Korean date format '{s}'")),
                    ));
                }
                DateFormatIssue::InvalidCalendarDate => {
                    findings.push(ValidationFinding::new(
                        "KGOV-005",
                        Severity::Error,
                        &entry.location,
                        format!("Invalid calendar date {:?} detected", entry.raw),
                        Some("Correct the month/day values to a valid calendar date".to_string()),
                    ));
                }
            }
            dates_out.push(entry);
        }
    }

    if config.require_official_date && dates_out.is_empty() {
        findings.push(ValidationFinding::new(
            "KGOV-005",
            Severity::Warning,
            "document",
            "No official date (e.g. '2026. 12. 21.') was found in the document",
            Some("Include an official date formatted as 'YYYY. M. D.'".to_string()),
        ));
    }
}

// ============================================================================
// 4. Official End-Mark (`끝.`) Placement Check (`KGOV-006`)
// ============================================================================

/// Trailing metadata / signature-block lines that legitimately appear *after* `끝.`
/// in Korean official 시행문 / 기안문 documents.
fn is_post_end_mark_metadata_line(trimmed: &str) -> bool {
    const POST_PREFIXES: &[&str] = &[
        "기안",
        "검토",
        "협조",
        "결재",
        "전결",
        "대결",
        "시행",
        "접수",
        "우 ",
        "우편",
        "전화",
        "전송",
        "팩스",
        "/",
        "공개",
        "비공개",
        "부분공개",
        "홈페이지",
        "전자우편",
    ];
    const SENDER_SUFFIXES: &[&str] = &[
        "장관",
        "차관",
        "청장",
        "처장",
        "위원장",
        "시장",
        "도지사",
        "구청장",
        "군수",
        "원장",
        "이사장",
        "사장",
        "총장",
        "교육감",
        "본부장",
        "국장",
        "과장",
    ];

    if POST_PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
        return true;
    }
    // Signature line like "행정안전부장관" or "서 울 특 별 시 장"
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.chars().count() <= 20 && SENDER_SUFFIXES.iter().any(|s| compact.ends_with(s)) {
        return true;
    }
    // Postal code line like "(03171) 서울특별시 ..."
    if trimmed.starts_with('(')
        && trimmed.len() >= 7
        && trimmed[1..6].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

fn line_ends_with_end_mark_exact(trimmed: &str) -> bool {
    if trimmed == "끝." {
        return true;
    }
    if let Some(before) = trimmed.strip_suffix("끝.") {
        // Must be separated from preceding text by whitespace (e.g. "내용입니다.  끝." or "붙임 1부.  끝.")
        before.ends_with(char::is_whitespace) || before.ends_with('\u{3000}')
    } else {
        false
    }
}

fn line_ends_with_end_mark_missing_dot(trimmed: &str) -> bool {
    if trimmed == "끝" {
        return true;
    }
    if let Some(before) = trimmed.strip_suffix("끝") {
        before.ends_with(char::is_whitespace) || before.ends_with('\u{3000}')
    } else {
        false
    }
}

fn check_end_mark(
    lines: &[(String, String)],
    config: &KoreanGovConfig,
    findings: &mut Vec<ValidationFinding>,
) -> EndMarkStatus {
    let non_empty: Vec<(usize, &str, &str)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, (loc, txt))| {
            let t = txt.trim();
            if t.is_empty() {
                None
            } else {
                Some((i, loc.as_str(), t))
            }
        })
        .collect();

    let mut exact_matches: Vec<(usize, String)> = Vec::new();
    let mut missing_dot_matches: Vec<(usize, String)> = Vec::new();

    for (pos_idx, (_, loc, t)) in non_empty.iter().enumerate() {
        if line_ends_with_end_mark_exact(t) {
            exact_matches.push((pos_idx, (*loc).to_string()));
        } else if line_ends_with_end_mark_missing_dot(t) {
            missing_dot_matches.push((pos_idx, (*loc).to_string()));
        }
    }

    if exact_matches.is_empty() {
        if let Some((_, loc)) = missing_dot_matches.last() {
            findings.push(ValidationFinding::new(
                "KGOV-006",
                Severity::Error,
                loc,
                "Official end-mark '끝' is missing its required trailing period (must be '끝.')",
                Some("Append a period to form the official end-mark '끝.'".to_string()),
            ));
            return EndMarkStatus {
                found: false,
                location: Some(loc.clone()),
                properly_placed: false,
                missing_period: true,
                duplicate_count: 0,
            };
        }

        if config.require_end_mark && !non_empty.is_empty() {
            findings.push(ValidationFinding::new(
                "KGOV-006",
                Severity::Error,
                "document:end",
                "Missing official end-mark '끝.' at the end of document body",
                Some(
                    "Add '  끝.' after the final sentence or attachment list per 공문서 작성 규정"
                        .to_string(),
                ),
            ));
        }

        return EndMarkStatus {
            found: false,
            location: None,
            properly_placed: !config.require_end_mark,
            missing_period: false,
            duplicate_count: 0,
        };
    }

    let duplicate_count = exact_matches.len().saturating_sub(1);
    if duplicate_count > 0 {
        findings.push(ValidationFinding::new(
            "KGOV-006",
            Severity::Warning,
            &exact_matches[0].1,
            format!(
                "Multiple official end-marks ('끝.') detected ({} occurrences)",
                exact_matches.len()
            ),
            Some("Keep only a single '끝.' at the conclusion of the body/attachments".to_string()),
        ));
    }

    let (last_pos, last_loc) = exact_matches[exact_matches.len() - 1].clone();

    // Check whether non-metadata body content continues after `끝.`.
    let trailing_body: Vec<&str> = non_empty[last_pos + 1..]
        .iter()
        .filter(|(_, _, t)| !is_post_end_mark_metadata_line(t))
        .map(|(_, loc, _)| *loc)
        .collect();

    let properly_placed = trailing_body.is_empty();
    if !properly_placed {
        findings.push(ValidationFinding::new(
            "KGOV-006",
            Severity::Error,
            &last_loc,
            format!(
                "Official end-mark '끝.' appears before {} remaining body paragraph(s) (e.g. {})",
                trailing_body.len(),
                trailing_body[0]
            ),
            Some("Move '끝.' to the end of the final body/attachment paragraph".to_string()),
        ));
    }

    EndMarkStatus {
        found: true,
        location: Some(last_loc),
        properly_placed,
        missing_period: false,
        duplicate_count,
    }
}

// ============================================================================
// 5. Agency Header & Title Consistency (`KGOV-007`)
// ============================================================================

const AGENCY_SUFFIXES: &[&str] = &[
    "행정안전부",
    "기획재정부",
    "과학기술정보통신부",
    "교육부",
    "외교부",
    "통일부",
    "법무부",
    "국방부",
    "문화체육관광부",
    "농림축산식품부",
    "산업통상자원부",
    "보건복지부",
    "환경부",
    "고용노동부",
    "여성가족부",
    "국토교통부",
    "해양수산부",
    "중소벤처기업부",
    "위원회",
    "특별시",
    "광역시",
    "특별자치시",
    "특별자치도",
    "공사",
    "공단",
    "연구원",
    "대학교",
    "시청",
    "구청",
    "군청",
    "부",
    "처",
    "청",
    "원",
];

fn extract_agency_name(text: &str) -> Option<String> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let char_count = compact.chars().count();
    if !(2..=24).contains(&char_count) {
        return None;
    }
    if compact.starts_with("수신")
        || compact.starts_with("제목")
        || compact.starts_with("붙임")
        || compact.starts_with("시행")
    {
        return None;
    }
    if AGENCY_SUFFIXES.iter().any(|suf| compact.ends_with(suf)) {
        return Some(compact);
    }
    None
}

fn extract_sender_agency_from_signature(text: &str) -> Option<String> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let char_count = compact.chars().count();
    if !(3..=24).contains(&char_count) {
        return None;
    }
    for title_suffix in [
        "장관",
        "청장",
        "처장",
        "위원장",
        "도지사",
        "시장",
        "구청장",
        "군수",
        "원장",
        "이사장",
        "총장",
    ] {
        if let Some(stem) = compact.strip_suffix(title_suffix)
            && stem.chars().count() >= 2
        {
            // Normalize e.g. "서울특별시" + "장" vs "행정안전부" + "장관"
            let normalized = match title_suffix {
                "시장" if !stem.ends_with('시') => format!("{stem}시"),
                "청장" if !stem.ends_with('청') => format!("{stem}청"),
                "처장" if !stem.ends_with('처') => format!("{stem}처"),
                "원장" if !stem.ends_with('원') => format!("{stem}원"),
                "구청장" if !stem.ends_with('구') => format!("{stem}구청"),
                "군수" if !stem.ends_with('군') => format!("{stem}군청"),
                "도지사" if !stem.ends_with('도') => format!("{stem}도"),
                _ => stem.to_string(),
            };
            return Some(normalized);
        }
    }
    None
}

fn extract_body_title_line(text: &str) -> Option<String> {
    let trimmed = text.trim();
    for prefix in ["제목:", "제목 :", "제 목:", "제 목 :", "제목", "제 목"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let cleaned =
                rest.trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == '：');
            if !cleaned.is_empty()
                && (prefix.contains(':')
                    || rest.starts_with(char::is_whitespace)
                    || rest.starts_with('\t'))
            {
                return Some(cleaned.trim().to_string());
            }
        }
    }
    None
}

fn normalize_comparable(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn check_agency_and_title(
    doc: &Document,
    lines: &[(String, String)],
    findings: &mut Vec<ValidationFinding>,
) -> (Option<String>, Option<String>) {
    // 1. Detect issuing agency in section headers or top 5 body paragraphs.
    let mut agency_header: Option<(String, String)> = None;
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (hi, hf) in sec.headers.iter().enumerate() {
            for p in &hf.paragraphs {
                if let Some(ag) = extract_agency_name(&p.plain_text()) {
                    agency_header = Some((format!("s{s_idx}:header={hi}"), ag));
                    break;
                }
            }
        }
    }
    if agency_header.is_none() {
        for (loc, text) in lines.iter().take(5) {
            if let Some(ag) = extract_agency_name(text) {
                agency_header = Some((loc.clone(), ag));
                break;
            }
        }
    }

    // 2. Detect sender agency signature near the end of the document.
    let mut sender_sig: Option<(String, String)> = None;
    for (loc, text) in lines.iter().rev().take(8) {
        if let Some(sig) = extract_sender_agency_from_signature(text) {
            sender_sig = Some((loc.clone(), sig));
            break;
        }
    }

    if let (Some((_, hdr_agency)), Some((sig_loc, sig_agency))) = (&agency_header, &sender_sig) {
        let h_norm = normalize_comparable(hdr_agency);
        let s_norm = normalize_comparable(sig_agency);
        if h_norm != s_norm && !h_norm.contains(&s_norm) && !s_norm.contains(&h_norm) {
            findings.push(ValidationFinding::new(
                "KGOV-007",
                Severity::Error,
                sig_loc,
                format!(
                    "Issuing agency mismatch: header declares '{hdr_agency}' but signature/sender indicates '{sig_agency}'"
                ),
                Some("Ensure top agency header and bottom sender signature match the same issuing organ".to_string()),
            ));
        }
    }

    // 3. Detect official `제목` line and compare with `doc.summary.title`.
    let mut body_title: Option<(String, String)> = None;
    for (loc, text) in lines.iter().take(12) {
        if let Some(t) = extract_body_title_line(text) {
            body_title = Some((loc.clone(), t));
            break;
        }
    }

    let summary_title = doc.summary.title.trim();
    match (&body_title, summary_title.is_empty()) {
        (Some((loc, bt)), false) => {
            let bn = normalize_comparable(bt);
            let sn = normalize_comparable(summary_title);
            if bn != sn && !bn.contains(&sn) && !sn.contains(&bn) {
                findings.push(ValidationFinding::new(
                    "KGOV-007",
                    Severity::Warning,
                    loc,
                    format!(
                        "Document body title ({bt:?}) does not match metadata DocumentSummary.title ({summary_title:?})"
                    ),
                    Some("Synchronize DocumentSummary.title with the official '제목' line".to_string()),
                ));
            }
        }
        (Some((loc, _)), true) => {
            findings.push(ValidationFinding::new(
                "KGOV-007",
                Severity::Warning,
                loc,
                "Official '제목' line is present in body, but DocumentSummary.title metadata is empty",
                Some("Populate DocumentSummary.title with the document's '제목' text".to_string()),
            ));
        }
        (None, true) => {
            findings.push(ValidationFinding::new(
                "KGOV-007",
                Severity::Warning,
                "document:summary",
                "Document lacks both an official '제목' line and DocumentSummary.title metadata",
                Some("Add a '제목' line and set DocumentSummary.title".to_string()),
            ));
        }
        (None, false) => {}
    }

    (agency_header.map(|(_, a)| a), body_title.map(|(_, t)| t))
}
