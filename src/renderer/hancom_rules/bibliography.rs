//! Academic Bibliography & In-Text Citation Formatter (APA 7th, IEEE, KCI Korean Citation Index).
//!
//! Pure-Rust, 100% deterministic, WASM-safe compiler supporting:
//! - **APA (7th ed.)**: Alphabetical author-year sorting, `a`/`b` same-author-year disambiguation,
//!   `&` author joins, in-text `(Kim & Lee, 2026)` / `(Kim et al., 2026)`, DOI/URL formatting.
//! - **IEEE**: Citation-order numeric numbering `[1]`, `[2]`, initials-first author formatting,
//!   in-text range collapsing `[1]–[3]`, `vol.`, `no.`, `pp.`, `doi:` conventions.
//! - **KCI (한국학술지인용색인 / Korean Citation Index)**: Korean-first 가나다 sorting followed by
//!   Western alphabetical entries, Hangul full-name formatting without comma (`홍길동, 이순신`),
//!   Korean in-text citations `(홍길동 외, 2026)`, KCI journal/book/thesis/conference rules.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Supported academic citation & bibliography styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CitationStyle {
    /// APA 7th Edition (American Psychological Association).
    #[default]
    Apa,
    /// IEEE Transactions / Conference numbered citation style.
    Ieee,
    /// KCI (한국학술지인용색인 / Korean Citation Index) standard format.
    Kci,
}

/// Bibliographic publication category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BibEntryKind {
    #[default]
    JournalArticle,
    Book,
    ConferencePaper,
    Thesis,
    BookChapter,
    WebPage,
    Report,
    Patent,
}

/// Structured author name supporting both Korean/CJK full names and Western family/given names.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BibAuthor {
    /// Family name / surname (e.g. `"Kim"`, `"홍"`).
    pub family: String,
    /// Given name (e.g. `"Minjun"`, `"길동"`).
    pub given: String,
    /// Explicit Korean/CJK name flag (`None` = auto-detect from Hangul/CJK characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_korean: Option<bool>,
}

impl BibAuthor {
    /// Construct a Western author `(family, given)`.
    pub fn western(family: impl Into<String>, given: impl Into<String>) -> Self {
        Self {
            family: family.into(),
            given: given.into(),
            is_korean: Some(false),
        }
    }

    /// Construct a Korean author from full name (e.g. `"홍길동"`) or `(family, given)`.
    pub fn korean(family: impl Into<String>, given: impl Into<String>) -> Self {
        Self {
            family: family.into(),
            given: given.into(),
            is_korean: Some(true),
        }
    }

    /// Construct a Korean author from a single full-name string (e.g. `"홍길동"`).
    pub fn korean_full(full_name: impl Into<String>) -> Self {
        let s = full_name.into();
        let trimmed = s.trim();
        let mut chars = trimmed.chars();
        if let Some(first) = chars.next() {
            let rest: String = chars.collect();
            Self {
                family: first.to_string(),
                given: rest,
                is_korean: Some(true),
            }
        } else {
            Self {
                family: String::new(),
                given: String::new(),
                is_korean: Some(true),
            }
        }
    }

    /// Returns `true` if this author should be formatted using Korean/East-Asian conventions.
    pub fn uses_korean_convention(&self) -> bool {
        if let Some(flag) = self.is_korean {
            return flag;
        }
        contains_hangul(&self.family) || contains_hangul(&self.given)
    }

    /// Full Korean/CJK concatenated name (`"홍길동"`).
    pub fn korean_full_name(&self) -> String {
        if self.given.is_empty() {
            self.family.trim().to_string()
        } else {
            format!("{}{}", self.family.trim(), self.given.trim())
        }
    }

    /// Extract Western initials (`"Min Jun"` -> `"M. J."`, `"Chul-Soo"` -> `"C.-S."`).
    pub fn western_initials(&self) -> String {
        let given = self.given.trim();
        if given.is_empty() {
            return String::new();
        }
        let mut parts = Vec::new();
        for token in given.split_whitespace() {
            if token.contains('-') {
                let hyph: Vec<String> = token
                    .split('-')
                    .filter_map(|sub| sub.chars().next().map(|c| format!("{}.", c.to_uppercase())))
                    .collect();
                if !hyph.is_empty() {
                    parts.push(hyph.join("-"));
                }
            } else if let Some(ch) = token.chars().next() {
                parts.push(format!("{}.", ch.to_uppercase()));
            }
        }
        parts.join(" ")
    }

    /// Sort key used for deterministic alphabetical / 가나다 ordering.
    pub fn sort_key(&self) -> String {
        if self.uses_korean_convention() {
            self.korean_full_name()
        } else {
            format!(
                "{}, {}",
                self.family.trim().to_lowercase(),
                self.given.trim().to_lowercase()
            )
        }
    }
}

/// Complete bibliographic record compatible with HWPX/BibTeX/CSL/KCI metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BibEntry {
    /// Unique citation key (e.g. `"hong2026"`, `"knuth1984"`).
    pub key: String,
    pub kind: BibEntryKind,
    pub authors: Vec<BibAuthor>,
    pub title: String,
    /// Journal name, conference proceedings, or parent book title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_title: Option<String>,
    pub year: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition: Option<String>,
    /// Degree descriptor for `Thesis` (e.g. `"박사학위논문"`, `"Ph.D. dissertation"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessed: Option<String>,
    /// Optional explicit language flag (`None` = auto-detect from title/authors).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_korean: Option<bool>,
}

impl BibEntry {
    /// Returns `true` when this entry is predominantly Korean (for KCI formatting & sorting).
    pub fn is_korean_entry(&self) -> bool {
        if let Some(flag) = self.is_korean {
            return flag;
        }
        contains_hangul(&self.title)
            || self
                .authors
                .first()
                .is_some_and(BibAuthor::uses_korean_convention)
    }
}

/// A single compiled bibliography item ready for layout & rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedBibItem {
    pub key: String,
    /// 1-based reference number (always populated; rendered as `[n]` in IEEE).
    pub index: usize,
    /// Optional year disambiguation suffix (`"a"`, `"b"` in APA/KCI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year_suffix: Option<String>,
    /// Final formatted reference string (plain text with standard italic markers or clean text).
    pub formatted: String,
}

/// Compiled bibliography + in-text citation lookup table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CompiledBibliography {
    pub style: CitationStyle,
    pub items: Vec<FormattedBibItem>,
    key_to_index: BTreeMap<String, usize>,
    key_to_year_suffix: BTreeMap<String, String>,
}

impl CompiledBibliography {
    /// Look up the 1-based IEEE/reference index of a citation key.
    pub fn index_of(&self, key: &str) -> Option<usize> {
        self.key_to_index.get(key).copied()
    }

    /// Look up the year disambiguation suffix (`"a"`, `"b"`, ...) if assigned.
    pub fn year_suffix_of(&self, key: &str) -> Option<&str> {
        self.key_to_year_suffix.get(key).map(String::as_str)
    }

    /// Render the complete bibliography as newline-separated paragraphs.
    pub fn to_plain_text(&self) -> String {
        self.items
            .iter()
            .map(|i| i.formatted.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Stateful bibliography compiler tracking entries, citation order, and style rules.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BibliographyCompiler {
    style: CitationStyle,
    entries: BTreeMap<String, BibEntry>,
    cited_order: Vec<String>,
}

impl BibliographyCompiler {
    pub fn new(style: CitationStyle) -> Self {
        Self {
            style,
            entries: BTreeMap::new(),
            cited_order: Vec::new(),
        }
    }

    pub fn style(&self) -> CitationStyle {
        self.style
    }

    pub fn set_style(&mut self, style: CitationStyle) {
        self.style = style;
    }

    /// Add or update a bibliographic entry.
    pub fn add_entry(&mut self, entry: BibEntry) {
        self.entries.insert(entry.key.clone(), entry);
    }

    /// Record a citation to `key` (preserving first-appearance order for IEEE).
    pub fn cite(&mut self, key: &str) {
        if !self.cited_order.iter().any(|k| k == key) {
            self.cited_order.push(key.to_string());
        }
    }

    /// Compile the bibliography. When `cited_only == true`, includes only cited entries;
    /// otherwise includes all registered entries (using citation order first for IEEE).
    pub fn compile(&self, cited_only: bool) -> CompiledBibliography {
        let mut selected: Vec<&BibEntry> = if cited_only {
            self.cited_order
                .iter()
                .filter_map(|k| self.entries.get(k))
                .collect()
        } else {
            let mut list: Vec<&BibEntry> = Vec::with_capacity(self.entries.len());
            for k in &self.cited_order {
                if let Some(e) = self.entries.get(k) {
                    list.push(e);
                }
            }
            for (k, e) in &self.entries {
                if !self.cited_order.iter().any(|c| c == k) {
                    list.push(e);
                }
            }
            list
        };

        // Style-specific sorting.
        match self.style {
            CitationStyle::Ieee => {
                // IEEE preserves citation order (already ordered by `cited_order` then key).
            }
            CitationStyle::Apa => {
                selected.sort_by(|a, b| {
                    let ka = apa_sort_tuple(a);
                    let kb = apa_sort_tuple(b);
                    ka.cmp(&kb)
                });
            }
            CitationStyle::Kci => {
                // KCI sorts Korean entries first in 가나다 order, then Western entries alphabetically.
                selected.sort_by(|a, b| {
                    let a_group = u8::from(!a.is_korean_entry());
                    let b_group = u8::from(!b.is_korean_entry());
                    (a_group, kci_sort_tuple(a)).cmp(&(b_group, kci_sort_tuple(b)))
                });
            }
        }

        // Compute year disambiguation suffixes (`a`, `b`, ...) for identical (author-group, year)
        // in APA and KCI styles.
        let mut group_counts: BTreeMap<(String, u16), usize> = BTreeMap::new();
        if matches!(self.style, CitationStyle::Apa | CitationStyle::Kci) {
            for e in &selected {
                let sig = author_disambig_key(e);
                *group_counts.entry((sig, e.year)).or_insert(0) += 1;
            }
        }
        let mut group_seen: BTreeMap<(String, u16), usize> = BTreeMap::new();
        let mut key_to_year_suffix = BTreeMap::new();
        let mut key_to_index = BTreeMap::new();
        let mut items = Vec::with_capacity(selected.len());

        for (i, entry) in selected.iter().enumerate() {
            let index = i + 1;
            key_to_index.insert(entry.key.clone(), index);

            let year_suffix = if matches!(self.style, CitationStyle::Apa | CitationStyle::Kci) {
                let sig = (author_disambig_key(entry), entry.year);
                if group_counts.get(&sig).copied().unwrap_or(0) > 1 {
                    let ord = group_seen.entry(sig).or_insert(0);
                    let letter = char::from(b'a' + ((*ord) % 26) as u8).to_string();
                    *ord += 1;
                    key_to_year_suffix.insert(entry.key.clone(), letter.clone());
                    Some(letter)
                } else {
                    None
                }
            } else {
                None
            };

            let formatted =
                format_bibliography_entry(entry, self.style, index, year_suffix.as_deref());
            items.push(FormattedBibItem {
                key: entry.key.clone(),
                index,
                year_suffix,
                formatted,
            });
        }

        CompiledBibliography {
            style: self.style,
            items,
            key_to_index,
            key_to_year_suffix,
        }
    }

    /// Format an in-text citation for one or more keys (e.g. `(Kim & Lee, 2026)`, `[1]–[3]`, `(홍길동 외, 2026)`).
    pub fn format_in_text(&self, keys: &[&str], compiled: &CompiledBibliography) -> String {
        if keys.is_empty() {
            return String::new();
        }
        match self.style {
            CitationStyle::Ieee => {
                let mut nums: Vec<usize> =
                    keys.iter().filter_map(|k| compiled.index_of(k)).collect();
                if nums.is_empty() {
                    return "[?]".to_string();
                }
                nums.sort_unstable();
                nums.dedup();
                format_ieee_number_ranges(&nums)
            }
            CitationStyle::Apa => {
                let parts: Vec<String> = keys
                    .iter()
                    .map(|k| {
                        let Some(e) = self.entries.get(*k) else {
                            return format!("{k}?");
                        };
                        let suffix = compiled.year_suffix_of(k).unwrap_or("");
                        format_apa_intext_single(e, suffix)
                    })
                    .collect();
                format!("({})", parts.join("; "))
            }
            CitationStyle::Kci => {
                let parts: Vec<String> = keys
                    .iter()
                    .map(|k| {
                        let Some(e) = self.entries.get(*k) else {
                            return format!("{k}?");
                        };
                        let suffix = compiled.year_suffix_of(k).unwrap_or("");
                        format_kci_intext_single(e, suffix)
                    })
                    .collect();
                format!("({})", parts.join("; "))
            }
        }
    }
}

/// Format a single bibliographic entry in the requested [`CitationStyle`].
pub fn format_bibliography_entry(
    entry: &BibEntry,
    style: CitationStyle,
    index: usize,
    year_suffix: Option<&str>,
) -> String {
    match style {
        CitationStyle::Apa => format_apa_entry(entry, year_suffix),
        CitationStyle::Ieee => format_ieee_entry(entry, index),
        CitationStyle::Kci => format_kci_entry(entry, year_suffix),
    }
}

fn format_apa_entry(entry: &BibEntry, year_suffix: Option<&str>) -> String {
    let authors = format_apa_authors(&entry.authors);
    let year_str = format_year_with_suffix(entry.year, year_suffix);
    let mut out = String::new();
    if !authors.is_empty() {
        out.push_str(&authors);
        out.push(' ');
    }
    out.push_str(&format!("({year_str}). "));

    match entry.kind {
        BibEntryKind::JournalArticle => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(journal) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" {journal}"));
                if let Some(vol) = non_empty(entry.volume.as_deref()) {
                    out.push_str(&format!(", {vol}"));
                    if let Some(iss) = non_empty(entry.issue.as_deref()) {
                        out.push_str(&format!("({iss})"));
                    }
                }
                if let Some(pages) = non_empty(entry.pages.as_deref()) {
                    out.push_str(&format!(", {}", normalize_page_dash(pages)));
                }
                out.push('.');
            }
        }
        BibEntryKind::Book => {
            out.push_str(entry.title.trim_end_matches('.'));
            if let Some(ed) = non_empty(entry.edition.as_deref()) {
                out.push_str(&format!(" ({ed})"));
            }
            out.push('.');
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}."));
            }
        }
        BibEntryKind::ConferencePaper => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(proc_title) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" In {proc_title}"));
                if let Some(pages) = non_empty(entry.pages.as_deref()) {
                    out.push_str(&format!(" (pp. {})", normalize_page_dash(pages)));
                }
                out.push('.');
            }
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}."));
            }
        }
        BibEntryKind::Thesis => {
            out.push_str(entry.title.trim_end_matches('.'));
            if let Some(deg) = non_empty(entry.degree.as_deref()) {
                out.push_str(&format!(" [{deg}]"));
            }
            out.push('.');
            if let Some(inst) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {inst}."));
            }
        }
        BibEntryKind::BookChapter => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(book) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" In {book}"));
                if let Some(pages) = non_empty(entry.pages.as_deref()) {
                    out.push_str(&format!(" (pp. {})", normalize_page_dash(pages)));
                }
                out.push('.');
            }
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}."));
            }
        }
        BibEntryKind::WebPage | BibEntryKind::Report | BibEntryKind::Patent => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}."));
            }
        }
    }

    if let Some(doi) = non_empty(entry.doi.as_deref()) {
        if doi.starts_with("http://") || doi.starts_with("https://") {
            out.push_str(&format!(" {doi}"));
        } else {
            out.push_str(&format!(" https://doi.org/{doi}"));
        }
    } else if let Some(url) = non_empty(entry.url.as_deref()) {
        out.push_str(&format!(" {url}"));
    }

    out
}

fn format_ieee_entry(entry: &BibEntry, index: usize) -> String {
    let authors = format_ieee_authors(&entry.authors);
    let mut out = format!("[{index}] ");
    if !authors.is_empty() {
        out.push_str(&authors);
        out.push_str(", ");
    }

    match entry.kind {
        BibEntryKind::JournalArticle => {
            out.push_str(&format!("\"{},\"", entry.title.trim_end_matches('.')));
            if let Some(journal) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" {journal}"));
            }
            if let Some(vol) = non_empty(entry.volume.as_deref()) {
                out.push_str(&format!(", vol. {vol}"));
            }
            if let Some(iss) = non_empty(entry.issue.as_deref()) {
                out.push_str(&format!(", no. {iss}"));
            }
            if let Some(pages) = non_empty(entry.pages.as_deref()) {
                out.push_str(&format!(", pp. {}", normalize_page_dash(pages)));
            }
            if entry.year > 0 {
                out.push_str(&format!(", {}", entry.year));
            }
            if let Some(doi) = non_empty(entry.doi.as_deref()) {
                out.push_str(&format!(", doi: {doi}"));
            }
            out.push('.');
        }
        BibEntryKind::Book => {
            out.push_str(entry.title.trim_end_matches('.'));
            if let Some(ed) = non_empty(entry.edition.as_deref()) {
                out.push_str(&format!(", {ed}"));
            }
            out.push('.');
            if let Some(loc) = non_empty(entry.location.as_deref()) {
                out.push_str(&format!(" {loc}:"));
            }
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}"));
            }
            if entry.year > 0 {
                out.push_str(&format!(", {}", entry.year));
            }
            out.push('.');
        }
        BibEntryKind::ConferencePaper => {
            out.push_str(&format!("\"{},\"", entry.title.trim_end_matches('.')));
            if let Some(proc_title) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" in {proc_title}"));
            }
            if let Some(loc) = non_empty(entry.location.as_deref()) {
                out.push_str(&format!(", {loc}"));
            }
            if entry.year > 0 {
                out.push_str(&format!(", {}", entry.year));
            }
            if let Some(pages) = non_empty(entry.pages.as_deref()) {
                out.push_str(&format!(", pp. {}", normalize_page_dash(pages)));
            }
            if let Some(doi) = non_empty(entry.doi.as_deref()) {
                out.push_str(&format!(", doi: {doi}"));
            }
            out.push('.');
        }
        BibEntryKind::Thesis => {
            out.push_str(&format!("\"{},\"", entry.title.trim_end_matches('.')));
            let deg = non_empty(entry.degree.as_deref()).unwrap_or("Ph.D. dissertation");
            out.push_str(&format!(" {deg}"));
            if let Some(inst) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(", {inst}"));
            }
            if let Some(loc) = non_empty(entry.location.as_deref()) {
                out.push_str(&format!(", {loc}"));
            }
            if entry.year > 0 {
                out.push_str(&format!(", {}", entry.year));
            }
            out.push('.');
        }
        BibEntryKind::BookChapter => {
            out.push_str(&format!("\"{},\"", entry.title.trim_end_matches('.')));
            if let Some(book) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" in {book}"));
            }
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(", {pub_name}"));
            }
            if entry.year > 0 {
                out.push_str(&format!(", {}", entry.year));
            }
            if let Some(pages) = non_empty(entry.pages.as_deref()) {
                out.push_str(&format!(", pp. {}", normalize_page_dash(pages)));
            }
            out.push('.');
        }
        BibEntryKind::WebPage | BibEntryKind::Report | BibEntryKind::Patent => {
            out.push_str(&format!("\"{},\"", entry.title.trim_end_matches('.')));
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name},"));
            }
            if entry.year > 0 {
                out.push_str(&format!(" {}.", entry.year));
            }
            if let Some(url) = non_empty(entry.url.as_deref()) {
                out.push_str(&format!(" [Online]. Available: {url}"));
            }
            if let Some(acc) = non_empty(entry.accessed.as_deref()) {
                out.push_str(&format!(" (accessed {acc})"));
            }
        }
    }

    out
}

fn format_kci_entry(entry: &BibEntry, year_suffix: Option<&str>) -> String {
    let is_ko = entry.is_korean_entry();
    let authors = format_kci_authors(&entry.authors, is_ko);
    let year_str = format_year_with_suffix(entry.year, year_suffix);
    let mut out = String::new();
    if !authors.is_empty() {
        out.push_str(&authors);
        out.push(' ');
    }
    out.push_str(&format!("({year_str}). "));

    match entry.kind {
        BibEntryKind::JournalArticle => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(journal) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" {journal}"));
                if let Some(vol) = non_empty(entry.volume.as_deref()) {
                    out.push_str(&format!(", {vol}"));
                    if let Some(iss) = non_empty(entry.issue.as_deref()) {
                        out.push_str(&format!("({iss})"));
                    }
                }
                if let Some(pages) = non_empty(entry.pages.as_deref()) {
                    out.push_str(&format!(", {pages}"));
                }
                out.push('.');
            }
        }
        BibEntryKind::Book => {
            out.push_str(entry.title.trim_end_matches('.'));
            if let Some(ed) = non_empty(entry.edition.as_deref()) {
                out.push_str(&format!(" ({ed})"));
            }
            out.push('.');
            if let Some(loc) = non_empty(entry.location.as_deref()) {
                out.push_str(&format!(" {loc}:"));
            }
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}."));
            }
        }
        BibEntryKind::ConferencePaper => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(conf) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" {conf}"));
                if let Some(pages) = non_empty(entry.pages.as_deref()) {
                    out.push_str(&format!(", {pages}"));
                }
                out.push('.');
            }
        }
        BibEntryKind::Thesis => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            let deg = non_empty(entry.degree.as_deref()).unwrap_or(if is_ko {
                "박사학위논문"
            } else {
                "Doctoral dissertation"
            });
            out.push_str(&format!(" {deg}"));
            if let Some(inst) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(", {inst}"));
            }
            out.push('.');
        }
        BibEntryKind::BookChapter => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(book) = non_empty(entry.container_title.as_deref()) {
                out.push_str(&format!(" {book}"));
                if let Some(pages) = non_empty(entry.pages.as_deref()) {
                    out.push_str(&format!(" ({pages})"));
                }
                out.push('.');
            }
            if let Some(loc) = non_empty(entry.location.as_deref()) {
                out.push_str(&format!(" {loc}:"));
            }
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}."));
            }
        }
        BibEntryKind::WebPage | BibEntryKind::Report | BibEntryKind::Patent => {
            out.push_str(entry.title.trim_end_matches('.'));
            out.push('.');
            if let Some(pub_name) = non_empty(entry.publisher.as_deref()) {
                out.push_str(&format!(" {pub_name}."));
            }
        }
    }

    if let Some(doi) = non_empty(entry.doi.as_deref()) {
        if doi.starts_with("http://") || doi.starts_with("https://") {
            out.push_str(&format!(" {doi}"));
        } else {
            out.push_str(&format!(" https://doi.org/{doi}"));
        }
    } else if let Some(url) = non_empty(entry.url.as_deref()) {
        out.push_str(&format!(" {url}"));
    }

    out
}

fn format_apa_authors(authors: &[BibAuthor]) -> String {
    if authors.is_empty() {
        return String::new();
    }
    let fmt_one = |a: &BibAuthor| -> String {
        if a.uses_korean_convention() {
            a.korean_full_name()
        } else {
            let init = a.western_initials();
            if init.is_empty() {
                a.family.trim().to_string()
            } else {
                format!("{}, {}", a.family.trim(), init)
            }
        }
    };

    if authors.len() == 1 {
        return fmt_one(&authors[0]);
    }
    if authors.len() <= 20 {
        let mut parts: Vec<String> = authors.iter().map(fmt_one).collect();
        let last = parts.pop().unwrap_or_default();
        format!("{}, & {last}", parts.join(", "))
    } else {
        let first_19: Vec<String> = authors.iter().take(19).map(fmt_one).collect();
        let last = fmt_one(&authors[authors.len() - 1]);
        format!("{}, ... {last}", first_19.join(", "))
    }
}

fn format_ieee_authors(authors: &[BibAuthor]) -> String {
    if authors.is_empty() {
        return String::new();
    }
    let fmt_one = |a: &BibAuthor| -> String {
        if a.uses_korean_convention() {
            a.korean_full_name()
        } else {
            let init = a.western_initials();
            if init.is_empty() {
                a.family.trim().to_string()
            } else {
                format!("{init} {}", a.family.trim())
            }
        }
    };

    if authors.len() >= 7 {
        return format!("{} et al.", fmt_one(&authors[0]));
    }
    match authors.len() {
        1 => fmt_one(&authors[0]),
        2 => format!("{} and {}", fmt_one(&authors[0]), fmt_one(&authors[1])),
        _ => {
            let mut parts: Vec<String> = authors.iter().map(fmt_one).collect();
            let last = parts.pop().unwrap_or_default();
            format!("{}, and {last}", parts.join(", "))
        }
    }
}

fn format_kci_authors(authors: &[BibAuthor], is_korean_entry: bool) -> String {
    if authors.is_empty() {
        return String::new();
    }
    if is_korean_entry {
        let names: Vec<String> = authors
            .iter()
            .map(|a| {
                if a.uses_korean_convention() {
                    a.korean_full_name()
                } else {
                    format!("{}, {}", a.family.trim(), a.western_initials())
                }
            })
            .collect();
        names.join(", ")
    } else {
        format_apa_authors(authors)
    }
}

fn format_apa_intext_single(entry: &BibEntry, suffix: &str) -> String {
    let year_str = format_year_with_suffix(
        entry.year,
        if suffix.is_empty() {
            None
        } else {
            Some(suffix)
        },
    );
    let author_str = match entry.authors.len() {
        0 => entry.title.trim().to_string(),
        1 => intext_name(&entry.authors[0]),
        2 => format!(
            "{} & {}",
            intext_name(&entry.authors[0]),
            intext_name(&entry.authors[1])
        ),
        _ => format!("{} et al.", intext_name(&entry.authors[0])),
    };
    format!("{author_str}, {year_str}")
}

fn format_kci_intext_single(entry: &BibEntry, suffix: &str) -> String {
    let year_str = format_year_with_suffix(
        entry.year,
        if suffix.is_empty() {
            None
        } else {
            Some(suffix)
        },
    );
    let is_ko = entry.is_korean_entry();
    let author_str = match entry.authors.len() {
        0 => entry.title.trim().to_string(),
        1 => intext_name(&entry.authors[0]),
        2 => {
            if is_ko {
                format!(
                    "{}, {}",
                    intext_name(&entry.authors[0]),
                    intext_name(&entry.authors[1])
                )
            } else {
                format!(
                    "{} & {}",
                    intext_name(&entry.authors[0]),
                    intext_name(&entry.authors[1])
                )
            }
        }
        _ => {
            if is_ko {
                format!("{} 외", intext_name(&entry.authors[0]))
            } else {
                format!("{} et al.", intext_name(&entry.authors[0]))
            }
        }
    };
    format!("{author_str}, {year_str}")
}

fn intext_name(a: &BibAuthor) -> String {
    if a.uses_korean_convention() {
        a.korean_full_name()
    } else {
        a.family.trim().to_string()
    }
}

fn format_ieee_number_ranges(sorted_unique: &[usize]) -> String {
    let mut parts = Vec::new();
    let mut i = 0;
    while i < sorted_unique.len() {
        let start = sorted_unique[i];
        let mut end = start;
        while i + 1 < sorted_unique.len() && sorted_unique[i + 1] == end + 1 {
            i += 1;
            end = sorted_unique[i];
        }
        if end >= start + 2 {
            parts.push(format!("[{start}]–[{end}]"));
        } else if end == start + 1 {
            parts.push(format!("[{start}], [{end}]"));
        } else {
            parts.push(format!("[{start}]"));
        }
        i += 1;
    }
    parts.join(", ")
}

fn format_year_with_suffix(year: u16, suffix: Option<&str>) -> String {
    if year == 0 {
        return "n.d.".to_string();
    }
    match suffix {
        Some(s) if !s.is_empty() => format!("{year}{s}"),
        _ => year.to_string(),
    }
}

fn author_disambig_key(entry: &BibEntry) -> String {
    entry
        .authors
        .iter()
        .map(BibAuthor::sort_key)
        .collect::<Vec<_>>()
        .join("|")
}

fn apa_sort_tuple(entry: &BibEntry) -> (String, u16, String) {
    let auth = entry
        .authors
        .iter()
        .map(BibAuthor::sort_key)
        .collect::<Vec<_>>()
        .join("|");
    (auth, entry.year, entry.title.to_lowercase())
}

fn kci_sort_tuple(entry: &BibEntry) -> (String, u16, String) {
    let auth = entry
        .authors
        .iter()
        .map(BibAuthor::sort_key)
        .collect::<Vec<_>>()
        .join("|");
    (auth, entry.year, entry.title.clone())
}

fn normalize_page_dash(pages: &str) -> String {
    pages.trim().replace("--", "–").replace('-', "–")
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|t| !t.is_empty())
}

fn contains_hangul(s: &str) -> bool {
    s.chars().any(|c| {
        let cp = c as u32;
        (0xAC00..=0xD7A3).contains(&cp)
            || (0x1100..=0x11FF).contains(&cp)
            || (0x3130..=0x318F).contains(&cp)
    })
}
