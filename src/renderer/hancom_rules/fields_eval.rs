//! Complete Deterministic Hancom Field Evaluator, TOC/LOT/LOF Compiler & Korean Choseong Index Compiler.
//!
//! 100% WASM-safe (zero `std::time` calls): all date/time formatting takes an explicit
//! injectable [`CalendarDateTime`].
//!
//! Covers:
//! - `Date` / `DocDate` / `Time` formatting with full Korean & ISO format strings
//!   (e.g. `yyyy년 M월 d일 (ddd) HH:mm`, `yyyy-MM-dd`, `tt hh:mm:ss`, `%Y년 %m월 %d일`).
//! - `Summary` metadata field evaluation (`title`/`제목`, `author`/`지은이`, `subject`/`주제`, etc.).
//! - `CrossRef` (`%xrf`) evaluation: `Page`, `AboveBelow` (`위`/`아래` & `above`/`below`),
//!   `BookmarkText`, and `ParaNum`.
//! - `PageNum` / `TotalPage` with all 19 Hancom [`NumberFormat`] scripts & [`PageNumPos`] decorators.
//! - `ClickHere` (`%clk`) guide-text suppression in `Print` profile when `dirty == false`.
//! - Automatic `TOC` (차례), `LOT` (표 차례), `LOF` (그림 차례), and `LOE` (수식 차례) compilation.
//! - Korean Choseong-grouped (`ㄱ..ㅎ` / `A..Z` / `0–9` / `#`) alphabetical `Index` (`찾아보기`) compiler.

use crate::model::{
    FieldControl, FieldKind, IndexMarkControl, NumberFormat, PageNumPos, RichFieldControl,
    RichFieldKind, SummaryInformation,
};
use crate::renderer::hancom_rules::numbering::format_hancom_number;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Render target profile controlling placeholder/guide field visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FieldRenderProfile {
    /// Interactive editing view (shows ClickHere instruction placeholders).
    Edit,
    /// Screen preview (shows ClickHere placeholders unless explicitly suppressed).
    #[default]
    Screen,
    /// Print/PDF export (suppresses clean/unfilled ClickHere placeholder text).
    Print,
}

/// Locale selection for date/weekday/AM-PM and `위`/`아래` cross-reference labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FieldLocale {
    #[default]
    Korean,
    English,
}

/// Pure, deterministic Gregorian civil date & time (zero `std::time` dependency, 100% WASM-safe).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CalendarDateTime {
    pub year: i32,
    /// `1..=12`
    pub month: u8,
    /// `1..=31`
    pub day: u8,
    /// `0..=23`
    pub hour: u8,
    /// `0..=59`
    pub minute: u8,
    /// `0..=59`
    pub second: u8,
}

impl Default for CalendarDateTime {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        }
    }
}

impl CalendarDateTime {
    pub const fn new(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    pub const fn date(year: i32, month: u8, day: u8) -> Self {
        Self::new(year, month, day, 0, 0, 0)
    }

    /// Returns `true` if `year` is a Gregorian leap year.
    pub const fn is_leap_year(year: i32) -> bool {
        (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
    }

    /// Parse ISO-8601 `"YYYY-MM-DD"` or `"YYYY-MM-DD[T ]HH:MM[:SS]"` into `CalendarDateTime`.
    pub fn parse_iso(s: &str) -> Option<Self> {
        let trimmed = s.trim();
        let (date_part, time_part) = match trimmed.find(['T', ' ']) {
            Some(idx) => (&trimmed[..idx], Some(trimmed[idx + 1..].trim())),
            None => (trimmed, None),
        };
        let mut d_it = date_part.split(['-', '.', '/']);
        let year: i32 = d_it.next()?.parse().ok()?;
        let month: u8 = d_it.next()?.parse().ok()?;
        let day: u8 = d_it.next()?.parse().ok()?;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        let (hour, minute, second) = if let Some(tp) = time_part {
            let core = tp.trim_end_matches('Z');
            let core = core.split(['+', '-']).next().unwrap_or(core);
            let mut t_it = core.split(':');
            let h: u8 = t_it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let m: u8 = t_it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let s: u8 = t_it
                .next()
                .and_then(|v| v.split('.').next())
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            (h.min(23), m.min(59), s.min(59))
        } else {
            (0, 0, 0)
        };
        Some(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }

    /// Day of week (`0 = Sunday`, `1 = Monday`, ..., `6 = Saturday`) via Tomohiko Sakamoto's algorithm.
    pub fn weekday_sun0(&self) -> u8 {
        const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let m = i32::from(self.month.clamp(1, 12));
        let d = i32::from(self.day.clamp(1, 31));
        let y = if m < 3 { self.year - 1 } else { self.year };
        let w =
            (y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + T[(m - 1) as usize] + d)
                .rem_euclid(7);
        w as u8
    }

    pub fn weekday_short_ko(&self) -> &'static str {
        const KO: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];
        KO[usize::from(self.weekday_sun0())]
    }

    pub fn weekday_full_ko(&self) -> &'static str {
        const KO: [&str; 7] = [
            "일요일",
            "월요일",
            "화요일",
            "수요일",
            "목요일",
            "금요일",
            "토요일",
        ];
        KO[usize::from(self.weekday_sun0())]
    }

    pub fn weekday_short_en(&self) -> &'static str {
        const EN: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        EN[usize::from(self.weekday_sun0())]
    }

    pub fn weekday_full_en(&self) -> &'static str {
        const EN: [&str; 7] = [
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
        ];
        EN[usize::from(self.weekday_sun0())]
    }

    pub fn month_short_en(&self) -> &'static str {
        const EN: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        EN[usize::from(self.month.clamp(1, 12) - 1)]
    }

    pub fn month_full_en(&self) -> &'static str {
        const EN: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        EN[usize::from(self.month.clamp(1, 12) - 1)]
    }

    /// Format this date/time according to a Hancom/ISO/strftime pattern string.
    ///
    /// Supported tokens:
    /// - `yyyy` / `YYYY` (4-digit year), `yy` (2-digit year)
    /// - `MMMM`, `MMM`, `MM`, `M`
    /// - `dddd` (full weekday), `ddd` (short weekday), `dd`, `d`
    /// - `HH`, `H` (24-hour), `hh`, `h` (12-hour)
    /// - `mm`, `m` (minute), `ss`, `s` (second)
    /// - `tt` / `a` (Korean `오전`/`오후` or English `AM`/`PM`)
    /// - `'literal'` single-quoted literal escapes
    /// - Legacy strftime `%Y`, `%y`, `%m`, `%d`, `%H`, `%I`, `%M`, `%S`, `%A`, `%a`, `%p`
    pub fn format(&self, pattern: &str, locale: FieldLocale) -> String {
        let effective_locale = if contains_hangul(pattern) {
            FieldLocale::Korean
        } else {
            locale
        };

        let chars: Vec<char> = pattern.chars().collect();
        let mut out = String::with_capacity(pattern.len() + 16);
        let mut i = 0;

        let hour12 = match self.hour % 12 {
            0 => 12,
            h => h,
        };
        let is_pm = self.hour >= 12;

        while i < chars.len() {
            let ch = chars[i];

            // Single-quoted literal string `'...'` (with `''` -> `'`).
            if ch == '\'' {
                i += 1;
                if i < chars.len() && chars[i] == '\'' {
                    out.push('\'');
                    i += 1;
                    continue;
                }
                while i < chars.len() && chars[i] != '\'' {
                    out.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() && chars[i] == '\'' {
                    i += 1;
                }
                continue;
            }

            // Strftime-style `%X` tokens used in HWP 5.0 date commands.
            if ch == '%' && i + 1 < chars.len() {
                match chars[i + 1] {
                    'Y' => out.push_str(&format!("{:04}", self.year)),
                    'y' => out.push_str(&format!("{:02}", self.year.rem_euclid(100))),
                    'm' => out.push_str(&format!("{:02}", self.month)),
                    'd' => out.push_str(&format!("{:02}", self.day)),
                    'H' => out.push_str(&format!("{:02}", self.hour)),
                    'I' => out.push_str(&format!("{:02}", hour12)),
                    'M' => out.push_str(&format!("{:02}", self.minute)),
                    'S' => out.push_str(&format!("{:02}", self.second)),
                    'A' => out.push_str(match effective_locale {
                        FieldLocale::Korean => self.weekday_full_ko(),
                        FieldLocale::English => self.weekday_full_en(),
                    }),
                    'a' => out.push_str(match effective_locale {
                        FieldLocale::Korean => self.weekday_short_ko(),
                        FieldLocale::English => self.weekday_short_en(),
                    }),
                    'p' => out.push_str(format_meridiem(is_pm, effective_locale)),
                    '%' => out.push('%'),
                    other => {
                        out.push('%');
                        out.push(other);
                    }
                }
                i += 2;
                continue;
            }

            // Match multi-character format tokens.
            let run_len = count_consecutive(&chars, i, ch);
            match ch {
                'y' | 'Y' if run_len >= 4 => {
                    out.push_str(&format!("{:04}", self.year));
                    i += 4;
                }
                'y' | 'Y' if run_len >= 2 => {
                    out.push_str(&format!("{:02}", self.year.rem_euclid(100)));
                    i += 2;
                }
                'M' if run_len >= 4 => {
                    match effective_locale {
                        FieldLocale::Korean => out.push_str(&format!("{}월", self.month)),
                        FieldLocale::English => out.push_str(self.month_full_en()),
                    }
                    i += 4;
                }
                'M' if run_len == 3 => {
                    match effective_locale {
                        FieldLocale::Korean => out.push_str(&format!("{}월", self.month)),
                        FieldLocale::English => out.push_str(self.month_short_en()),
                    }
                    i += 3;
                }
                'M' if run_len == 2 => {
                    out.push_str(&format!("{:02}", self.month));
                    i += 2;
                }
                'M' => {
                    out.push_str(&self.month.to_string());
                    i += 1;
                }
                'd' if run_len >= 4 => {
                    out.push_str(match effective_locale {
                        FieldLocale::Korean => self.weekday_full_ko(),
                        FieldLocale::English => self.weekday_full_en(),
                    });
                    i += 4;
                }
                'd' if run_len == 3 => {
                    out.push_str(match effective_locale {
                        FieldLocale::Korean => self.weekday_short_ko(),
                        FieldLocale::English => self.weekday_short_en(),
                    });
                    i += 3;
                }
                'd' if run_len == 2 => {
                    out.push_str(&format!("{:02}", self.day));
                    i += 2;
                }
                'd' => {
                    out.push_str(&self.day.to_string());
                    i += 1;
                }
                'H' if run_len >= 2 => {
                    out.push_str(&format!("{:02}", self.hour));
                    i += 2;
                }
                'H' => {
                    out.push_str(&self.hour.to_string());
                    i += 1;
                }
                'h' if run_len >= 2 => {
                    out.push_str(&format!("{:02}", hour12));
                    i += 2;
                }
                'h' => {
                    out.push_str(&hour12.to_string());
                    i += 1;
                }
                'm' if run_len >= 2 => {
                    out.push_str(&format!("{:02}", self.minute));
                    i += 2;
                }
                'm' => {
                    out.push_str(&self.minute.to_string());
                    i += 1;
                }
                's' if run_len >= 2 => {
                    out.push_str(&format!("{:02}", self.second));
                    i += 2;
                }
                's' => {
                    out.push_str(&self.second.to_string());
                    i += 1;
                }
                't' if run_len >= 2 => {
                    out.push_str(format_meridiem(is_pm, effective_locale));
                    i += 2;
                }
                'a' if run_len == 1
                    && (i == 0 || !chars[i - 1].is_ascii_alphabetic())
                    && (i + 1 >= chars.len() || !chars[i + 1].is_ascii_alphabetic()) =>
                {
                    out.push_str(format_meridiem(is_pm, effective_locale));
                    i += 1;
                }
                _ => {
                    out.push(ch);
                    i += 1;
                }
            }
        }

        out
    }
}

fn format_meridiem(is_pm: bool, locale: FieldLocale) -> &'static str {
    match (locale, is_pm) {
        (FieldLocale::Korean, false) => "오전",
        (FieldLocale::Korean, true) => "오후",
        (FieldLocale::English, false) => "AM",
        (FieldLocale::English, true) => "PM",
    }
}

fn count_consecutive(chars: &[char], start: usize, target: char) -> usize {
    let mut n = 0;
    while start + n < chars.len() && chars[start + n] == target {
        n += 1;
    }
    n
}

/// Hancom Cross-Reference (`%xrf`) display mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CrossRefDisplayKind {
    /// Target page number (e.g. `"12"`, `"XII"`).
    #[default]
    Page,
    /// Relative vertical/page direction (`"위"` / `"아래"` or `"above"` / `"below"`).
    AboveBelow,
    /// Target bookmark / heading / caption text.
    BookmarkText,
    /// Target paragraph outline/list numbering label (e.g. `"2.1.3."`).
    ParaNum,
}

impl CrossRefDisplayKind {
    pub fn from_token(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "above_below" | "abovebelow" | "position" | "relative" | "위아래" => {
                Self::AboveBelow
            }
            "bookmark_text" | "bookmarktext" | "text" | "content" | "책갈피내용" | "내용" => {
                Self::BookmarkText
            }
            "para_num" | "paranum" | "number" | "outline" | "문단번호" | "개요번호" => {
                Self::ParaNum
            }
            _ => Self::Page,
        }
    }
}

/// Physical & semantic location of a bookmark / heading / caption target in the document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossRefTarget {
    pub name: String,
    /// 0-based physical page index.
    pub page_index: usize,
    /// 1-based display page number.
    pub page_number: u32,
    pub section_index: usize,
    pub para_index: usize,
    pub y_px: f64,
    /// Resolved text content of the bookmark/heading/caption.
    pub text: String,
    /// Resolved paragraph/outline number label (e.g. `"1.2.3."`).
    pub para_num: String,
}

/// Source coordinates where a field is being evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct FieldEvalSite {
    pub page_index: usize,
    /// 1-based display page number at this site.
    pub page_number: u32,
    pub section_index: usize,
    pub para_index: usize,
    pub y_px: f64,
    pub number_format: NumberFormat,
}

/// Document-wide deterministic field evaluation environment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FieldEvalContext {
    /// Injected current date/time (100% deterministic, WASM-safe).
    pub now: CalendarDateTime,
    /// Optional document creation/saved date (`DocDate`).
    pub doc_date: Option<CalendarDateTime>,
    pub locale: FieldLocale,
    pub profile: FieldRenderProfile,
    pub summary: SummaryInformation,
    pub total_pages: u32,
    pub document_path: String,
    pub user_info: BTreeMap<String, String>,
    pub mail_merge: BTreeMap<String, String>,
    pub targets: BTreeMap<String, CrossRefTarget>,
    /// Optional compiled TOC text for `TableOfContents` fields.
    pub compiled_toc_text: String,
    /// Optional page number decorator.
    pub page_num_pos: Option<PageNumPos>,
}

impl FieldEvalContext {
    pub fn new(now: CalendarDateTime) -> Self {
        Self {
            now,
            total_pages: 1,
            ..Self::default()
        }
    }

    pub fn register_target(&mut self, target: CrossRefTarget) {
        self.targets.insert(target.name.clone(), target);
    }

    /// Look up a cross-reference target by exact or case-insensitive name.
    pub fn find_target(&self, name: &str) -> Option<&CrossRefTarget> {
        let trimmed = name.trim();
        self.targets.get(trimmed).or_else(|| {
            self.targets
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(trimmed))
                .map(|(_, v)| v)
        })
    }

    /// Evaluate a `Date` or `DocDate` pattern string.
    pub fn eval_date(&self, pattern: &str, is_doc_date: bool) -> String {
        let dt = if is_doc_date {
            self.doc_date
                .or_else(|| CalendarDateTime::parse_iso(&self.summary.date))
                .or_else(|| CalendarDateTime::parse_iso(&self.summary.created))
                .unwrap_or(self.now)
        } else {
            self.now
        };
        let fmt = if pattern.trim().is_empty() {
            match self.locale {
                FieldLocale::Korean => "yyyy년 M월 d일",
                FieldLocale::English => "yyyy-MM-dd",
            }
        } else {
            pattern.trim()
        };
        dt.format(fmt, self.locale)
    }

    /// Evaluate a `Summary` field key (`title`/`제목`, `author`/`지은이`, etc.).
    pub fn eval_summary(&self, key: &str) -> String {
        match key.trim().to_ascii_lowercase().as_str() {
            "title" | "제목" => self.summary.title.clone(),
            "subject" | "주제" => self.summary.subject.clone(),
            "author" | "지은이" | "작성자" => self.summary.author.clone(),
            "date" | "날짜" => self.summary.date.clone(),
            "keywords" | "키워드" | "검색어" => self.summary.keywords.clone(),
            "comments" | "comment" | "설명" | "비고" => self.summary.comments.clone(),
            "last_saved_by" | "lastsavedby" | "마지막 저장" => {
                self.summary.last_saved_by.clone()
            }
            "created" | "작성일" => self.summary.created.clone(),
            "modified" | "수정일" => self.summary.modified.clone(),
            "revision" | "버전" => self.summary.revision.clone(),
            _ => String::new(),
        }
    }

    /// Evaluate a `CrossRef` field given target name, display kind, and source location.
    pub fn eval_cross_ref(
        &self,
        target_name: &str,
        kind: CrossRefDisplayKind,
        site: &FieldEvalSite,
    ) -> String {
        let Some(target) = self.find_target(target_name) else {
            return "?".to_string();
        };
        match kind {
            CrossRefDisplayKind::Page => {
                format_hancom_number(site.number_format, target.page_number.max(1), None)
            }
            CrossRefDisplayKind::AboveBelow => {
                let is_above = compare_positions(
                    (
                        target.page_index,
                        target.section_index,
                        target.para_index,
                        target.y_px,
                    ),
                    (
                        site.page_index,
                        site.section_index,
                        site.para_index,
                        site.y_px,
                    ),
                ) == std::cmp::Ordering::Less;
                match (self.locale, is_above) {
                    (FieldLocale::Korean, true) => "위".to_string(),
                    (FieldLocale::Korean, false) => "아래".to_string(),
                    (FieldLocale::English, true) => "above".to_string(),
                    (FieldLocale::English, false) => "below".to_string(),
                }
            }
            CrossRefDisplayKind::BookmarkText => target.text.clone(),
            CrossRefDisplayKind::ParaNum => target.para_num.clone(),
        }
    }

    /// Evaluate a `PageNum` or `TotalPage` field.
    pub fn eval_page_num(&self, site: &FieldEvalSite, is_total_page: bool) -> String {
        let val = if is_total_page {
            self.total_pages.max(1)
        } else {
            site.page_number.max(1)
        };
        if !is_total_page && let Some(pos) = &self.page_num_pos {
            return pos.format_page(val);
        }
        format_hancom_number(site.number_format, val, None)
    }

    /// Evaluate a `ClickHere` (`%clk`) field honoring `dirty` and [`FieldRenderProfile`].
    pub fn eval_click_here(&self, field: &RichFieldControl) -> String {
        if field.dirty && !field.guide_residue && !field.text.is_empty() {
            return field.text.clone();
        }
        match self.profile {
            FieldRenderProfile::Print => String::new(),
            FieldRenderProfile::Screen | FieldRenderProfile::Edit => {
                if !field.instruction.is_empty() {
                    field.instruction.clone()
                } else {
                    field.text.clone()
                }
            }
        }
    }

    /// Evaluate any [`RichFieldControl`] deterministically.
    pub fn evaluate_rich_field(&self, field: &RichFieldControl, site: &FieldEvalSite) -> String {
        match &field.kind {
            RichFieldKind::Date => {
                let fmt = field
                    .parameters
                    .get_str("Format")
                    .or_else(|| non_empty_str(&field.command))
                    .unwrap_or("");
                self.eval_date(fmt, false)
            }
            RichFieldKind::DocDate => {
                let fmt = field
                    .parameters
                    .get_str("Format")
                    .or_else(|| non_empty_str(&field.command))
                    .unwrap_or("");
                self.eval_date(fmt, true)
            }
            RichFieldKind::Summary => {
                let key = field
                    .parameters
                    .get_str("Key")
                    .or_else(|| non_empty_str(&field.command))
                    .or_else(|| non_empty_str(&field.name))
                    .unwrap_or("title");
                self.eval_summary(key)
            }
            RichFieldKind::CrossRef => {
                let (target, kind) = parse_crossref_spec(
                    field
                        .parameters
                        .get_str("Target")
                        .or(field.parameters.get_str("Bookmark")),
                    field
                        .parameters
                        .get_str("Kind")
                        .or(field.parameters.get_str("Type")),
                    &field.name,
                    &field.command,
                );
                self.eval_cross_ref(&target, kind, site)
            }
            RichFieldKind::PageNum => {
                let is_total = is_total_page_spec(&field.name, &field.command);
                self.eval_page_num(site, is_total)
            }
            RichFieldKind::ClickHere => self.eval_click_here(field),
            RichFieldKind::Path => self.document_path.clone(),
            RichFieldKind::UserInfo => {
                let key = non_empty_str(&field.command)
                    .or_else(|| non_empty_str(&field.name))
                    .unwrap_or("");
                self.user_info.get(key).cloned().unwrap_or_default()
            }
            RichFieldKind::MailMerge => {
                let key = non_empty_str(&field.command)
                    .or_else(|| non_empty_str(&field.name))
                    .unwrap_or("");
                self.mail_merge
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| field.text.clone())
            }
            RichFieldKind::TableOfContents => {
                if !self.compiled_toc_text.is_empty() {
                    self.compiled_toc_text.clone()
                } else {
                    field.text.clone()
                }
            }
            _ => field.text.clone(),
        }
    }

    /// Evaluate a legacy [`FieldControl`] deterministically.
    pub fn evaluate_legacy_field(&self, field: &FieldControl, site: &FieldEvalSite) -> String {
        let rich = RichFieldControl::from(field);
        match &field.kind {
            FieldKind::Date => self.eval_date(&field.command, false),
            FieldKind::PageNum => {
                let is_total = is_total_page_spec(&field.name, &field.command);
                self.eval_page_num(site, is_total)
            }
            FieldKind::ClickHere => self.eval_click_here(&rich),
            FieldKind::Unknown(tag) => {
                let up = tag.trim().to_ascii_uppercase();
                match up.as_str() {
                    "TOTALPAGE" | "TOTAL_PAGE" | "TOTALPAGES" => self.eval_page_num(site, true),
                    "CROSSREF" | "CROSS_REF" | "%XRF" => {
                        let (target, kind) =
                            parse_crossref_spec(None, None, &field.name, &field.command);
                        self.eval_cross_ref(&target, kind, site)
                    }
                    "SUMMARY" | "%SMR" => {
                        let key = non_empty_str(&field.command)
                            .or_else(|| non_empty_str(&field.name))
                            .unwrap_or("title");
                        self.eval_summary(key)
                    }
                    _ => self.evaluate_rich_field(&rich, site),
                }
            }
            _ => self.evaluate_rich_field(&rich, site),
        }
    }
}

fn compare_positions(
    a: (usize, usize, usize, f64),
    b: (usize, usize, usize, f64),
) -> std::cmp::Ordering {
    a.0.cmp(&b.0)
        .then_with(|| a.1.cmp(&b.1))
        .then_with(|| a.2.cmp(&b.2))
        .then_with(|| a.3.total_cmp(&b.3))
}

fn parse_crossref_spec(
    param_target: Option<&str>,
    param_kind: Option<&str>,
    name: &str,
    command: &str,
) -> (String, CrossRefDisplayKind) {
    let mut target = param_target.map(str::trim).unwrap_or("").to_string();
    let mut kind = param_kind
        .map(CrossRefDisplayKind::from_token)
        .unwrap_or(CrossRefDisplayKind::Page);

    let cmd = command.trim();
    let body = strip_ascii_prefix_ci(cmd, "crossref:").unwrap_or(cmd);
    for seg in body.split([';', '|', '&']) {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        if let Some((k, v)) = s.split_once('=') {
            match k.trim().to_ascii_lowercase().as_str() {
                "target" | "bookmark" | "ref" => {
                    if target.is_empty() {
                        target = v.trim().to_string();
                    }
                }
                "kind" | "type" | "display" => {
                    kind = CrossRefDisplayKind::from_token(v);
                }
                _ => {}
            }
        } else if target.is_empty() {
            target = s.to_string();
        }
    }

    if target.is_empty() {
        target = name.trim().to_string();
    }
    (target, kind)
}

fn is_total_page_spec(name: &str, command: &str) -> bool {
    let nu = name.trim().to_ascii_uppercase();
    let cu = command.trim().to_ascii_uppercase();
    nu.contains("TOTAL")
        || cu.contains("TOTAL")
        || name.contains("총쪽수")
        || command.contains("총쪽수")
}

fn strip_ascii_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn non_empty_str(s: &str) -> Option<&str> {
    let t = s.trim();
    if t.is_empty() { None } else { Some(t) }
}

// ── TOC / LOT / LOF / LOE Automatic Compiler ─────────────────────────────────

/// Tab leader pattern between TOC/LOT/LOF entry title and right-aligned page number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TabLeaderKind {
    None,
    #[default]
    Dot,
    Dash,
    Underline,
}

impl TabLeaderKind {
    pub const fn leader_str(self) -> &'static str {
        match self {
            Self::None => " ",
            Self::Dot => " ...... ",
            Self::Dash => " ------ ",
            Self::Underline => " ______ ",
        }
    }
}

/// Source heading record fed into [`TocCompiler`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocHeadingSource {
    /// 1-based heading level (`1..=10`).
    pub level: u8,
    /// Optional resolved outline number prefix (e.g. `"1.2."`).
    pub number_prefix: String,
    pub title: String,
    pub page_number: u32,
    pub bookmark_name: Option<String>,
    /// True when marked with Hancom `TitleMark { ignore: true }` (`Mign`).
    pub ignored_title_mark: bool,
}

/// Compiled TOC line ready for layout or plain-text substitution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledTocLine {
    pub level: u8,
    pub number_prefix: String,
    pub title: String,
    pub page_number: u32,
    pub formatted_page: String,
    pub leader: TabLeaderKind,
    pub rendered_line: String,
}

/// Configuration for automatic TOC (`차례`) compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocConfig {
    /// Maximum 1-based outline level included (`1..=10`, default `3`).
    pub max_level: u8,
    pub leader: TabLeaderKind,
    pub page_number_format: NumberFormat,
    pub include_number_prefix: bool,
    pub show_page_numbers: bool,
}

impl Default for TocConfig {
    fn default() -> Self {
        Self {
            max_level: 3,
            leader: TabLeaderKind::Dot,
            page_number_format: NumberFormat::Digit,
            include_number_prefix: true,
            show_page_numbers: true,
        }
    }
}

/// Automatic Table of Contents (`차례`) compiler.
pub struct TocCompiler;

impl TocCompiler {
    pub fn compile(headings: &[TocHeadingSource], config: &TocConfig) -> Vec<CompiledTocLine> {
        let max_lvl = config.max_level.clamp(1, 10);
        let mut out = Vec::new();
        for h in headings {
            if h.ignored_title_mark || h.level == 0 || h.level > max_lvl {
                continue;
            }
            let title_trimmed = h.title.trim();
            if title_trimmed.is_empty() {
                continue;
            }
            let formatted_page =
                format_hancom_number(config.page_number_format, h.page_number.max(1), None);
            let indent = "  ".repeat(usize::from(h.level.saturating_sub(1)));
            let label = if config.include_number_prefix && !h.number_prefix.trim().is_empty() {
                format!("{} {}", h.number_prefix.trim(), title_trimmed)
            } else {
                title_trimmed.to_string()
            };
            let rendered_line = if config.show_page_numbers {
                format!(
                    "{indent}{label}{}{formatted_page}",
                    config.leader.leader_str()
                )
            } else {
                format!("{indent}{label}")
            };
            out.push(CompiledTocLine {
                level: h.level,
                number_prefix: h.number_prefix.clone(),
                title: title_trimmed.to_string(),
                page_number: h.page_number,
                formatted_page,
                leader: config.leader,
                rendered_line,
            });
        }
        out
    }

    pub fn render_plain_text(lines: &[CompiledTocLine]) -> String {
        lines
            .iter()
            .map(|l| l.rendered_line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Caption list category (`LOT` 표 차례, `LOF` 그림 차례, `LOE` 수식 차례).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CaptionListKind {
    /// List of Tables (`표 차례`).
    Table,
    /// List of Figures (`그림 차례`).
    Figure,
    /// List of Equations (`수식 차례`).
    Equation,
}

/// Source caption entry collected during pagination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionEntrySource {
    pub kind: CaptionListKind,
    /// Label prefix (e.g. `"표 1"`, `"그림 2"`, `"Table 1"`).
    pub label: String,
    pub caption_text: String,
    pub page_number: u32,
}

/// Compiled LOT / LOF / LOE entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledCaptionLine {
    pub kind: CaptionListKind,
    pub label: String,
    pub caption_text: String,
    pub page_number: u32,
    pub formatted_page: String,
    pub rendered_line: String,
}

/// Automatic List of Tables (`LOT`), List of Figures (`LOF`), and List of Equations (`LOE`) compiler.
pub struct CaptionListCompiler;

impl CaptionListCompiler {
    pub fn compile(
        sources: &[CaptionEntrySource],
        kind: CaptionListKind,
        leader: TabLeaderKind,
        page_format: NumberFormat,
    ) -> Vec<CompiledCaptionLine> {
        sources
            .iter()
            .filter(|s| s.kind == kind)
            .map(|s| {
                let formatted_page = format_hancom_number(page_format, s.page_number.max(1), None);
                let label = s.label.trim().to_string();
                let caption = s.caption_text.trim().to_string();
                let full_title = if label.is_empty() {
                    caption.clone()
                } else if caption.is_empty() {
                    label.clone()
                } else {
                    format!("{label}. {caption}")
                };
                let rendered_line = format!("{full_title}{}{formatted_page}", leader.leader_str());
                CompiledCaptionLine {
                    kind,
                    label,
                    caption_text: caption,
                    page_number: s.page_number,
                    formatted_page,
                    rendered_line,
                }
            })
            .collect()
    }
}

// ── Korean Choseong-Grouped Alphabetical Index (`찾아보기`) Compiler ──────────

/// Canonical grouping bucket for Hancom `찾아보기` (Index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum IndexGroup {
    /// Korean Choseong group (`0..=13` for 14-bucket `ㄱ..ㅎ`, or `0..=18` in 19-choseong mode).
    KoreanChoseong(char),
    /// Latin letter bucket (`'A'..='Z'`).
    Latin(char),
    /// Numeric bucket (`0–9`).
    Numeric,
    /// Symbols / other scripts (`#`).
    Symbol,
}

impl IndexGroup {
    /// Display header label for this index section.
    pub fn label(self) -> String {
        match self {
            Self::KoreanChoseong(ch) | Self::Latin(ch) => ch.to_string(),
            Self::Numeric => "0–9".to_string(),
            Self::Symbol => "#".to_string(),
        }
    }

    /// Deterministic Hancom ordering key (Korean `ㄱ..ㅎ` first, then `A..Z`, then `0–9`, then `#`).
    pub fn sort_rank(self) -> (u8, u32) {
        match self {
            Self::KoreanChoseong(ch) => (0, korean_choseong_rank(ch)),
            Self::Latin(ch) => (1, ch.to_ascii_uppercase() as u32),
            Self::Numeric => (2, 0),
            Self::Symbol => (3, 0),
        }
    }
}

/// Classify the leading character of an index term into its [`IndexGroup`].
///
/// When `fold_tense_consonants == true` (standard Korean dictionary & Hancom `찾아보기` 14-group
/// behavior), tense consonants fold into their base initial (`ㄲ→ㄱ`, `ㄸ→ㄷ`, `ㅃ→ㅂ`, `ㅆ→ㅅ`, `ㅉ→ㅈ`).
pub fn classify_index_group(term: &str, fold_tense_consonants: bool) -> IndexGroup {
    let Some(ch) = term.trim().chars().next() else {
        return IndexGroup::Symbol;
    };
    let cp = ch as u32;

    // 1. Precomposed Hangul Syllable (`가`..`힣`, U+AC00..=U+D7A3)
    if (0xAC00..=0xD7A3).contains(&cp) {
        const CHOSEONG_19: [char; 19] = [
            'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ',
            'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
        ];
        let cho_idx = ((cp - 0xAC00) / 588) as usize;
        let raw = CHOSEONG_19[cho_idx];
        return IndexGroup::KoreanChoseong(if fold_tense_consonants {
            fold_tense_choseong(raw)
        } else {
            raw
        });
    }

    // 2. Hangul Jamo Choseong (`U+1100..=U+1112`)
    if (0x1100..=0x1112).contains(&cp) {
        const CHOSEONG_19: [char; 19] = [
            'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ',
            'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
        ];
        let raw = CHOSEONG_19[(cp - 0x1100) as usize];
        return IndexGroup::KoreanChoseong(if fold_tense_consonants {
            fold_tense_choseong(raw)
        } else {
            raw
        });
    }

    // 3. Compatibility Jamo consonants (`ㄱ..ㅎ`)
    if let Some(base) = compat_jamo_to_choseong(ch) {
        return IndexGroup::KoreanChoseong(if fold_tense_consonants {
            fold_tense_choseong(base)
        } else {
            base
        });
    }

    // 4. ASCII Latin & common Latin-1 accented letters
    if ch.is_ascii_alphabetic() {
        return IndexGroup::Latin(ch.to_ascii_uppercase());
    }
    if let Some(folded) = fold_latin_diacritic(ch) {
        return IndexGroup::Latin(folded);
    }

    // 5. Digits
    if ch.is_ascii_digit() {
        return IndexGroup::Numeric;
    }

    IndexGroup::Symbol
}

const fn fold_tense_choseong(ch: char) -> char {
    match ch {
        'ㄲ' => 'ㄱ',
        'ㄸ' => 'ㄷ',
        'ㅃ' => 'ㅂ',
        'ㅆ' => 'ㅅ',
        'ㅉ' => 'ㅈ',
        other => other,
    }
}

const fn compat_jamo_to_choseong(ch: char) -> Option<char> {
    match ch {
        'ㄱ' | 'ㄲ' | 'ㄴ' | 'ㄷ' | 'ㄸ' | 'ㄹ' | 'ㅁ' | 'ㅂ' | 'ㅃ' | 'ㅅ' | 'ㅆ' | 'ㅇ'
        | 'ㅈ' | 'ㅉ' | 'ㅊ' | 'ㅋ' | 'ㅌ' | 'ㅍ' | 'ㅎ' => Some(ch),
        _ => None,
    }
}

const fn korean_choseong_rank(ch: char) -> u32 {
    match ch {
        'ㄱ' => 0,
        'ㄲ' => 1,
        'ㄴ' => 2,
        'ㄷ' => 3,
        'ㄸ' => 4,
        'ㄹ' => 5,
        'ㅁ' => 6,
        'ㅂ' => 7,
        'ㅃ' => 8,
        'ㅅ' => 9,
        'ㅆ' => 10,
        'ㅇ' => 11,
        'ㅈ' => 12,
        'ㅉ' => 13,
        'ㅊ' => 14,
        'ㅋ' => 15,
        'ㅌ' => 16,
        'ㅍ' => 17,
        'ㅎ' => 18,
        _ => 99,
    }
}

const fn fold_latin_diacritic(ch: char) -> Option<char> {
    match ch {
        'À'..='Å' | 'à'..='å' => Some('A'),
        'Ç' | 'ç' => Some('C'),
        'È'..='Ë' | 'è'..='ë' => Some('E'),
        'Ì'..='Ï' | 'ì'..='ï' => Some('I'),
        'Ñ' | 'ñ' => Some('N'),
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' => Some('O'),
        'Ù'..='Ü' | 'ù'..='ü' => Some('U'),
        'Ý' | 'ý' | 'ÿ' => Some('Y'),
        _ => None,
    }
}

/// Source index mark occurrence collected during pagination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexOccurrence {
    pub mark: IndexMarkControl,
    pub page_number: u32,
}

/// Secondary sub-entry under a primary index term.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledIndexSubEntry {
    pub second_key: String,
    pub pages: Vec<u32>,
    pub formatted_pages: String,
}

/// Primary index entry with optional direct page list and sorted secondary sub-entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledIndexEntry {
    pub first_key: String,
    pub pages: Vec<u32>,
    pub formatted_pages: String,
    pub sub_entries: Vec<CompiledIndexSubEntry>,
}

/// Grouped index section (`ㄱ`, `ㄴ`, ..., `A`, `B`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledIndexSection {
    pub group: IndexGroup,
    pub header: String,
    pub entries: Vec<CompiledIndexEntry>,
}

/// Configuration for [`IndexCompiler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexConfig {
    /// Fold tense consonants `ㄲ/ㄸ/ㅃ/ㅆ/ㅉ` into the 14 canonical Korean groups `ㄱ..ㅎ`.
    pub fold_tense_consonants: bool,
    /// Collapse consecutive page runs of length >= 3 (`3, 4, 5` -> `3–5`).
    pub collapse_page_ranges: bool,
    pub page_number_format: NumberFormat,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            fold_tense_consonants: true,
            collapse_page_ranges: true,
            page_number_format: NumberFormat::Digit,
        }
    }
}

/// Korean Choseong-grouped alphabetical `Index` (`찾아보기`) compiler.
pub struct IndexCompiler;

impl IndexCompiler {
    pub fn compile(
        occurrences: &[IndexOccurrence],
        config: &IndexConfig,
    ) -> Vec<CompiledIndexSection> {
        // Merge primary & secondary keys deterministically.
        // Map: (group_rank, group) -> Map<first_key_lower_sort, (display_first_key, direct_pages, BTreeMap<second_key, pages>)>
        type EntryBucket = (String, BTreeSet<u32>, BTreeMap<String, BTreeSet<u32>>);
        let mut grouped: BTreeMap<((u8, u32), IndexGroup), BTreeMap<String, EntryBucket>> =
            BTreeMap::new();

        for occ in occurrences {
            let first = occ.mark.first_key.trim();
            if first.is_empty() {
                continue;
            }
            let second = occ.mark.second_key.trim();
            let group = classify_index_group(first, config.fold_tense_consonants);
            let group_key = (group.sort_rank(), group);
            let sort_first = first.to_lowercase();

            let entry = grouped
                .entry(group_key)
                .or_default()
                .entry(sort_first)
                .or_insert_with(|| (first.to_string(), BTreeSet::new(), BTreeMap::new()));

            if second.is_empty() {
                entry.1.insert(occ.page_number.max(1));
            } else {
                entry
                    .2
                    .entry(second.to_string())
                    .or_default()
                    .insert(occ.page_number.max(1));
            }
        }

        let mut sections = Vec::with_capacity(grouped.len());
        for ((_, group), entries_map) in grouped {
            let mut entries = Vec::with_capacity(entries_map.len());
            for (_, (first_key, direct_pages_set, subs_map)) in entries_map {
                let pages: Vec<u32> = direct_pages_set.into_iter().collect();
                let formatted_pages = format_index_pages(
                    &pages,
                    config.collapse_page_ranges,
                    config.page_number_format,
                );
                let mut sub_entries = Vec::with_capacity(subs_map.len());
                for (second_key, sub_pages_set) in subs_map {
                    let sp: Vec<u32> = sub_pages_set.into_iter().collect();
                    let sfmt = format_index_pages(
                        &sp,
                        config.collapse_page_ranges,
                        config.page_number_format,
                    );
                    sub_entries.push(CompiledIndexSubEntry {
                        second_key,
                        pages: sp,
                        formatted_pages: sfmt,
                    });
                }
                entries.push(CompiledIndexEntry {
                    first_key,
                    pages,
                    formatted_pages,
                    sub_entries,
                });
            }
            sections.push(CompiledIndexSection {
                group,
                header: group.label(),
                entries,
            });
        }
        sections
    }

    /// Render compiled index sections as human-readable structured plain text.
    pub fn render_plain_text(sections: &[CompiledIndexSection]) -> String {
        let mut lines = Vec::new();
        for sec in sections {
            lines.push(format!("[{}]", sec.header));
            for entry in &sec.entries {
                if entry.formatted_pages.is_empty() {
                    lines.push(entry.first_key.clone());
                } else {
                    lines.push(format!("{}, {}", entry.first_key, entry.formatted_pages));
                }
                for sub in &entry.sub_entries {
                    lines.push(format!("  {}, {}", sub.second_key, sub.formatted_pages));
                }
            }
        }
        lines.join("\n")
    }
}

fn format_index_pages(pages: &[u32], collapse_ranges: bool, format: NumberFormat) -> String {
    if pages.is_empty() {
        return String::new();
    }
    if !collapse_ranges {
        return pages
            .iter()
            .map(|&p| format_hancom_number(format, p, None))
            .collect::<Vec<_>>()
            .join(", ");
    }

    let mut out = Vec::new();
    let mut i = 0;
    while i < pages.len() {
        let start = pages[i];
        let mut end = start;
        while i + 1 < pages.len() && pages[i + 1] == end + 1 {
            i += 1;
            end = pages[i];
        }
        if end >= start + 2 {
            out.push(format!(
                "{}–{}",
                format_hancom_number(format, start, None),
                format_hancom_number(format, end, None)
            ));
        } else if end == start + 1 {
            out.push(format_hancom_number(format, start, None));
            out.push(format_hancom_number(format, end, None));
        } else {
            out.push(format_hancom_number(format, start, None));
        }
        i += 1;
    }
    out.join(", ")
}

fn contains_hangul(s: &str) -> bool {
    s.chars().any(|c| {
        let cp = c as u32;
        (0xAC00..=0xD7A3).contains(&cp)
            || (0x1100..=0x11FF).contains(&cp)
            || (0x3130..=0x318F).contains(&cp)
    })
}
