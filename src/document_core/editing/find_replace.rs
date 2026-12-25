//! Rich Style-Aware, Split-Run & Capture-Group Regex Find/Replace Engine.
//!
//! Pure-Rust, ReDoS-proof (linear-time Pike-VM NFA), and 100% WASM-safe.
//!
//! Capabilities:
//! - Literal, case-insensitive, whole-word, Hangul Choseong (`ㅎㄱ` → `한글`/`한국`),
//!   and linear-time [`BoundedRegex`] with `$0` / `$1`..`$9` / `${1}`..`${9}` capture groups.
//! - [`StyleFilter`] matching bold, italic, underline, strikeout, font family name,
//!   font size (`pt` / min / max), text color, and highlight/shade color.
//! - [`FindScope`] covering body paragraphs, table cells (including nested tables),
//!   headers, footers, footnotes/endnotes, textboxes, and shapes.
//! - Transparent matching and style-preserving replacement across split [`Run`] boundaries,
//!   plus optional [`CharFormatMods`] replacement formatting overrides, committed inside a
//!   **single atomic Undo transaction** on [`DocumentCore`].

use crate::document_core::DocumentCore;
use crate::document_core::commands::{CharFormatMods, intern_char_shape, intern_font};
use crate::document_core::editing::commit_editing_mutation;
use crate::document_core::layout_cache::DirtyRegion;
use crate::error::{Hwp2xError, Result};
use crate::model::{
    CharShape, DocInfo, Document, InlineControl, Paragraph, Run, Table, UnderlineKind,
};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Public Options, Filters, Scope, Match & Report Types
// ---------------------------------------------------------------------------

/// Matching algorithm mode for [`FindOptions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FindMode {
    /// Exact or case-insensitive literal substring search.
    #[default]
    Literal,
    /// Linear-time [`BoundedRegex`] search with `$0`..`$9` capture group extraction.
    Regex,
    /// Hangul initial-consonant (`초성`) search (`"ㅎㄱ"` matches `"한글"`, `"한국"`).
    Choseong,
}

/// Scope mask controlling which document containers [`find_all`] and [`replace_all`] traverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindScope {
    pub body: bool,
    pub tables: bool,
    pub headers: bool,
    pub footers: bool,
    pub footnotes: bool,
    pub text_boxes: bool,
}

impl Default for FindScope {
    fn default() -> Self {
        Self::all()
    }
}

impl FindScope {
    /// Enables every document container (body, tables, headers, footers, footnotes, textboxes).
    pub const fn all() -> Self {
        Self {
            body: true,
            tables: true,
            headers: true,
            footers: true,
            footnotes: true,
            text_boxes: true,
        }
    }

    /// Searches body paragraphs only (excluding tables, headers, footers, footnotes, textboxes).
    pub const fn body_only() -> Self {
        Self {
            body: true,
            tables: false,
            headers: false,
            footers: false,
            footnotes: false,
            text_boxes: false,
        }
    }

    /// Searches table cells only.
    pub const fn tables_only() -> Self {
        Self {
            body: false,
            tables: true,
            headers: false,
            footers: false,
            footnotes: false,
            text_boxes: false,
        }
    }
}

/// Optional character-formatting predicate applied to candidate matches.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StyleFilter {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<UnderlineKind>,
    pub strikeout: Option<bool>,
    /// Case-insensitive substring or exact match against the run's Hangul or Latin font face name.
    pub font_name: Option<String>,
    /// Exact font size in points (matched within ±0.05pt tolerance).
    pub font_size_pt: Option<f64>,
    pub min_font_size_pt: Option<f64>,
    pub max_font_size_pt: Option<f64>,
    pub text_color: Option<ColorRef>,
    pub shade_color: Option<Option<ColorRef>>,
}

impl StyleFilter {
    /// Returns `true` if `cs` (resolved within `doc_info`) satisfies all specified filter fields.
    pub fn matches(&self, doc_info: &DocInfo, cs: &CharShape) -> bool {
        if let Some(b) = self.bold
            && cs.bold != b
        {
            return false;
        }
        if let Some(it) = self.italic
            && cs.italic != it
        {
            return false;
        }
        if let Some(ul) = self.underline
            && cs.underline != ul
        {
            return false;
        }
        if let Some(st) = self.strikeout
            && cs.strikeout != st
        {
            return false;
        }
        if let Some(ref target_font) = self.font_name {
            let needle = target_font.to_lowercase();
            let hangul_font = doc_info.font_name(cs.font_ids[0]).to_lowercase();
            let latin_font = doc_info.font_name(cs.font_ids[1]).to_lowercase();
            if !hangul_font.contains(&needle) && !latin_font.contains(&needle) {
                return false;
            }
        }
        let size_pt = cs.base_size.to_pt();
        if let Some(pt) = self.font_size_pt
            && (size_pt - pt).abs() > 0.05
        {
            return false;
        }
        if let Some(min_pt) = self.min_font_size_pt
            && size_pt + 0.05 < min_pt
        {
            return false;
        }
        if let Some(max_pt) = self.max_font_size_pt
            && size_pt - 0.05 > max_pt
        {
            return false;
        }
        if let Some(col) = self.text_color
            && cs.text_color != col
        {
            return false;
        }
        if let Some(shade) = self.shade_color
            && cs.shade_color != shade
        {
            return false;
        }
        true
    }
}

/// Complete query configuration for [`find_all`] and [`replace_all`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindOptions {
    pub query: String,
    pub mode: FindMode,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub style_filter: Option<StyleFilter>,
    pub scope: FindScope,
    /// Optional cap on maximum matches returned (`None` = unlimited).
    pub max_matches: Option<usize>,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            mode: FindMode::Literal,
            case_sensitive: true,
            whole_word: false,
            style_filter: None,
            scope: FindScope::all(),
            max_matches: None,
        }
    }
}

impl FindOptions {
    pub fn literal(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            mode: FindMode::Literal,
            ..Self::default()
        }
    }

    pub fn regex(pattern: impl Into<String>) -> Self {
        Self {
            query: pattern.into(),
            mode: FindMode::Regex,
            ..Self::default()
        }
    }

    pub fn choseong(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            mode: FindMode::Choseong,
            ..Self::default()
        }
    }

    pub fn case_insensitive(mut self) -> Self {
        self.case_sensitive = false;
        self
    }

    pub fn whole_word(mut self) -> Self {
        self.whole_word = true;
        self
    }

    pub fn with_style(mut self, filter: StyleFilter) -> Self {
        self.style_filter = Some(filter);
        self
    }

    pub fn with_scope(mut self, scope: FindScope) -> Self {
        self.scope = scope;
        self
    }
}

/// Specification for [`replace_all`]: replacement template, capture expansion, and optional
/// formatting overrides applied to every replaced span.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceSpec {
    pub replacement: String,
    /// When `true` and [`FindMode::Regex`] is active, expands `$0`, `$&`, `$1`..`$9`,
    /// `${1}`..`${9}`, and `$$` backreferences inside `replacement`.
    pub expand_captures: bool,
    /// Optional character formatting overrides applied on top of the matched run's `CharShape`.
    pub format_override: Option<CharFormatMods>,
}

impl ReplaceSpec {
    pub fn new(replacement: impl Into<String>) -> Self {
        Self {
            replacement: replacement.into(),
            expand_captures: true,
            format_override: None,
        }
    }

    pub fn literal(replacement: impl Into<String>) -> Self {
        Self {
            replacement: replacement.into(),
            expand_captures: false,
            format_override: None,
        }
    }

    pub fn with_format(mut self, mods: CharFormatMods) -> Self {
        self.format_override = Some(mods);
        self
    }
}

/// Exact structural address of a [`FindMatch`] inside a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MatchLocation {
    Body {
        section: usize,
        paragraph: usize,
    },
    TableCell {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
        cell_paragraph: usize,
    },
    Header {
        section: usize,
        header_index: usize,
        paragraph: usize,
    },
    Footer {
        section: usize,
        footer_index: usize,
        paragraph: usize,
    },
    Footnote {
        section: usize,
        paragraph: usize,
        footnote_index: usize,
        note_paragraph: usize,
        is_endnote: bool,
    },
    TextBox {
        section: usize,
        paragraph: usize,
        textbox_index: usize,
        box_paragraph: usize,
    },
}

/// A single match returned by [`find_all`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindMatch {
    pub location: MatchLocation,
    /// 0-based character offset within the paragraph's flattened text.
    pub char_start: usize,
    pub char_end: usize,
    /// 0-based UTF-8 byte offset within the matched contiguous text segment.
    pub byte_start: usize,
    pub byte_end: usize,
    pub matched_text: String,
    /// Captured groups (`captures[0]` = full match `$0`, `captures[1]` = `$1`, ..., up to `$9`).
    pub captures: Vec<Option<String>>,
    /// `char_shape_id` of the first matched character.
    pub start_char_shape_id: u16,
}

/// Summary report returned by [`replace_all`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceReport {
    pub matches_found: usize,
    pub replacements_made: usize,
    pub affected_locations: Vec<MatchLocation>,
    pub revision_after: u64,
}

// ---------------------------------------------------------------------------
// BoundedRegex — Linear-Time Pike-VM NFA with Capture Groups ($0..$9)
// ---------------------------------------------------------------------------

const MAX_CAPTURE_GROUPS: usize = 9;
const NUM_SLOTS: usize = (MAX_CAPTURE_GROUPS + 1) * 2; // 20 slots for $0..$9

/// ReDoS-proof linear-time Pike-VM regular expression engine supporting `$0`..`$9`
/// capture groups, character classes (`[가-힣]`, `[^0-9]`), shorthands (`\d`, `\w`, `\s`),
/// anchors (`^`, `$`, `\b`, `\B`), inline `(?i)`, and greedy/lazy quantifiers.
#[derive(Debug, Clone)]
pub struct BoundedRegex {
    pattern: String,
    states: Vec<VmState>,
    start: usize,
    case_insensitive: bool,
    group_count: usize,
}

/// Single regex match span (character offsets) with `$0`..`$9` capture group spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexMatch {
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<(usize, usize)>>,
}

#[derive(Debug, Clone)]
enum CharMatcher {
    AnyNonNewline,
    Exact(char),
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

#[derive(Debug, Clone)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

impl CharMatcher {
    fn matches(&self, ch: char, case_insensitive: bool) -> bool {
        match self {
            Self::AnyNonNewline => ch != '\n' && ch != '\r',
            Self::Exact(target) => chars_eq(ch, *target, case_insensitive),
            Self::Class { negated, items } => {
                let hit = items.iter().any(|item| item.matches(ch, case_insensitive));
                if *negated { !hit } else { hit }
            }
        }
    }
}

impl ClassItem {
    fn matches(&self, ch: char, case_insensitive: bool) -> bool {
        match self {
            Self::Single(t) => chars_eq(ch, *t, case_insensitive),
            Self::Range(lo, hi) => {
                if ch >= *lo && ch <= *hi {
                    return true;
                }
                if case_insensitive {
                    let lo_l = to_lower_single(*lo);
                    let hi_l = to_lower_single(*hi);
                    let ch_l = to_lower_single(ch);
                    ch_l >= lo_l && ch_l <= hi_l
                } else {
                    false
                }
            }
            Self::Digit => ch.is_ascii_digit(),
            Self::NonDigit => !ch.is_ascii_digit(),
            Self::Word => is_word_char(ch),
            Self::NonWord => !is_word_char(ch),
            Self::Space => ch.is_whitespace(),
            Self::NonSpace => !ch.is_whitespace(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssertKind {
    StartOfText,
    EndOfText,
    WordBoundary,
    NonWordBoundary,
}

impl AssertKind {
    fn holds(self, chars: &[char], pos: usize) -> bool {
        match self {
            Self::StartOfText => pos == 0,
            Self::EndOfText => pos == chars.len(),
            Self::WordBoundary => {
                let prev_w = pos > 0 && is_word_char(chars[pos - 1]);
                let next_w = pos < chars.len() && is_word_char(chars[pos]);
                prev_w != next_w
            }
            Self::NonWordBoundary => {
                let prev_w = pos > 0 && is_word_char(chars[pos - 1]);
                let next_w = pos < chars.len() && is_word_char(chars[pos]);
                prev_w == next_w
            }
        }
    }
}

#[derive(Debug, Clone)]
enum VmState {
    Char(CharMatcher, usize),
    Split(usize, usize),
    Jump(usize),
    Save(usize, usize),
    Assert(AssertKind, usize),
    Match,
}

#[derive(Debug, Clone)]
enum RegexAst {
    Empty,
    Matcher(CharMatcher),
    Assert(AssertKind),
    Concat(Vec<RegexAst>),
    Alt(Vec<RegexAst>),
    Group {
        index: Option<usize>,
        inner: Box<RegexAst>,
    },
    Repeat {
        inner: Box<RegexAst>,
        min: usize,
        max: Option<usize>,
        lazy: bool,
    },
}

impl BoundedRegex {
    pub const MAX_PATTERN_CHARS: usize = 4096;
    pub const MAX_STATES: usize = 8192;
    pub const MAX_REPEAT: usize = 256;

    /// Compiles `pattern` into a bounded linear-time Pike-VM NFA.
    pub fn compile(pattern: &str, case_insensitive: bool) -> Result<Self> {
        let chars: Vec<char> = pattern.chars().collect();
        if chars.len() > Self::MAX_PATTERN_CHARS {
            return Err(Hwp2xError::Command(format!(
                "Regex pattern length {} exceeds limit {}",
                chars.len(),
                Self::MAX_PATTERN_CHARS
            )));
        }
        let mut parser = RegexParser::new(&chars, case_insensitive);
        let ast = parser.parse_all()?;
        let effective_ci = parser.case_insensitive;
        let group_count = parser.group_count.min(MAX_CAPTURE_GROUPS);

        let mut compiler = VmCompiler::new();
        let (body_start, body_end) = compiler.compile(&ast)?;
        let save_end = compiler.push(VmState::Save(1, 0))?;
        let match_id = compiler.push(VmState::Match)?;
        compiler.states[body_end] = VmState::Jump(save_end);
        compiler.states[save_end] = VmState::Save(1, match_id);
        let start = compiler.push(VmState::Save(0, body_start))?;

        Ok(Self {
            pattern: pattern.to_string(),
            states: compiler.states,
            start,
            case_insensitive: effective_ci,
            group_count,
        })
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    pub fn group_count(&self) -> usize {
        self.group_count
    }

    /// Finds the leftmost match starting at or after `start_pos` (in char indices).
    pub fn find_at(&self, chars: &[char], start_pos: usize) -> Option<RegexMatch> {
        if start_pos > chars.len() {
            return None;
        }
        let n_states = self.states.len();
        let mut visited_gen = vec![0u32; n_states];
        let mut gen_id = 1u32;

        let mut current: Vec<(usize, [Option<usize>; NUM_SLOTS])> = Vec::with_capacity(64);
        let mut next: Vec<(usize, [Option<usize>; NUM_SLOTS])> = Vec::with_capacity(64);
        let mut best: Option<[Option<usize>; NUM_SLOTS]> = None;

        for pos in start_pos..=chars.len() {
            // Seed a fresh unanchored start thread only if no earlier start has matched yet.
            if best.is_none() {
                let empty_slots = [None; NUM_SLOTS];
                self.add_thread(
                    self.start,
                    empty_slots,
                    chars,
                    pos,
                    &mut current,
                    &mut visited_gen,
                    gen_id,
                );
            }

            if current.is_empty() {
                break;
            }

            gen_id = gen_id.wrapping_add(1).max(1);
            next.clear();

            for &(sid, slots) in &current {
                match &self.states[sid] {
                    VmState::Match => {
                        // Leftmost-first: first Match thread wins over lower-priority threads.
                        best = Some(slots);
                        break;
                    }
                    VmState::Char(matcher, target)
                        if pos < chars.len()
                            && matcher.matches(chars[pos], self.case_insensitive) =>
                    {
                        self.add_thread(
                            *target,
                            slots,
                            chars,
                            pos + 1,
                            &mut next,
                            &mut visited_gen,
                            gen_id,
                        );
                    }
                    _ => {}
                }
            }

            std::mem::swap(&mut current, &mut next);
            if best.is_some() && current.is_empty() {
                break;
            }
        }

        let slots = best?;
        let m_start = slots[0].unwrap_or(start_pos);
        let m_end = slots[1].unwrap_or(m_start);
        let mut groups = Vec::with_capacity(self.group_count + 1);
        for g in 0..=self.group_count {
            let s = slots[g * 2];
            let e = slots[g * 2 + 1];
            match (s, e) {
                (Some(a), Some(b)) if a <= b => groups.push(Some((a, b))),
                _ => groups.push(None),
            }
        }
        Some(RegexMatch {
            start: m_start,
            end: m_end,
            groups,
        })
    }

    /// Finds all non-overlapping matches inside `text`.
    pub fn find_all(&self, text: &str) -> Vec<RegexMatch> {
        let chars: Vec<char> = text.chars().collect();
        self.find_all_chars(&chars)
    }

    pub fn find_all_chars(&self, chars: &[char]) -> Vec<RegexMatch> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos <= chars.len() {
            let Some(m) = self.find_at(chars, pos) else {
                break;
            };
            let next_pos = if m.end > m.start { m.end } else { m.end + 1 };
            out.push(m);
            if next_pos > chars.len() {
                break;
            }
            pos = next_pos;
        }
        out
    }

    /// Expands `$0`, `$&`, `$1`..`$9`, `${0}`..`${9}`, and `$$` in `template`.
    pub fn expand_replacement(template: &str, captures: &[Option<String>]) -> String {
        let chars: Vec<char> = template.chars().collect();
        let mut out = String::with_capacity(template.len());
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == '$' && i + 1 < chars.len() {
                match chars[i + 1] {
                    '$' => {
                        out.push('$');
                        i += 2;
                        continue;
                    }
                    '&' => {
                        if let Some(Some(s)) = captures.first() {
                            out.push_str(s);
                        }
                        i += 2;
                        continue;
                    }
                    d if d.is_ascii_digit() => {
                        let idx = (d as u8 - b'0') as usize;
                        if let Some(Some(s)) = captures.get(idx) {
                            out.push_str(s);
                        }
                        i += 2;
                        continue;
                    }
                    '{' => {
                        if let Some(rel_close) = chars[i + 2..].iter().position(|&c| c == '}') {
                            let num_str: String = chars[i + 2..i + 2 + rel_close].iter().collect();
                            if let Ok(idx) = num_str.parse::<usize>() {
                                if let Some(Some(s)) = captures.get(idx) {
                                    out.push_str(s);
                                }
                                i += 2 + rel_close + 1;
                                continue;
                            }
                        }
                    }
                    _ => {}
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn add_thread(
        &self,
        start_sid: usize,
        start_slots: [Option<usize>; NUM_SLOTS],
        chars: &[char],
        pos: usize,
        list: &mut Vec<(usize, [Option<usize>; NUM_SLOTS])>,
        visited_gen: &mut [u32],
        gen_id: u32,
    ) {
        // Explicit stack preserving exact DFS priority order.
        let mut stack: Vec<(usize, [Option<usize>; NUM_SLOTS])> = Vec::with_capacity(16);
        stack.push((start_sid, start_slots));

        while let Some((sid, mut slots)) = stack.pop() {
            if visited_gen[sid] == gen_id {
                continue;
            }
            visited_gen[sid] = gen_id;

            match &self.states[sid] {
                VmState::Jump(target) => {
                    stack.push((*target, slots));
                }
                VmState::Split(first, second) => {
                    // Push second first so `first` is popped and explored first (higher priority).
                    stack.push((*second, slots));
                    stack.push((*first, slots));
                }
                VmState::Save(slot_idx, target) => {
                    if *slot_idx < NUM_SLOTS {
                        slots[*slot_idx] = Some(pos);
                    }
                    stack.push((*target, slots));
                }
                VmState::Assert(kind, target) => {
                    if kind.holds(chars, pos) {
                        stack.push((*target, slots));
                    }
                }
                VmState::Char(_, _) | VmState::Match => {
                    list.push((sid, slots));
                }
            }
        }
    }
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
    case_insensitive: bool,
    group_count: usize,
}

impl<'a> RegexParser<'a> {
    fn new(chars: &'a [char], case_insensitive: bool) -> Self {
        Self {
            chars,
            pos: 0,
            case_insensitive,
            group_count: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_all(&mut self) -> Result<RegexAst> {
        let ast = self.parse_alt()?;
        if self.pos < self.chars.len() {
            return Err(Hwp2xError::Command(format!(
                "Unexpected regex token '{}' at position {}",
                self.chars[self.pos], self.pos
            )));
        }
        Ok(ast)
    }

    fn parse_alt(&mut self) -> Result<RegexAst> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1
            && let Some(single) = branches.pop()
        {
            Ok(single)
        } else {
            Ok(RegexAst::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<RegexAst> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ')' || ch == '|' {
                break;
            }
            let atom = self.parse_atom()?;
            let quantified = self.parse_quantifier(atom)?;
            items.push(quantified);
        }
        match items.len() {
            0 => Ok(RegexAst::Empty),
            1 => Ok(items.pop().unwrap_or(RegexAst::Empty)),
            _ => Ok(RegexAst::Concat(items)),
        }
    }

    fn parse_atom(&mut self) -> Result<RegexAst> {
        let ch = self
            .peek()
            .ok_or_else(|| Hwp2xError::Command("Unexpected end of regex".to_string()))?;
        match ch {
            '^' => {
                self.pos += 1;
                Ok(RegexAst::Assert(AssertKind::StartOfText))
            }
            '$' => {
                self.pos += 1;
                Ok(RegexAst::Assert(AssertKind::EndOfText))
            }
            '.' => {
                self.pos += 1;
                Ok(RegexAst::Matcher(CharMatcher::AnyNonNewline))
            }
            '(' => {
                self.pos += 1;
                // Check for (?i) or (?:...)
                if self.peek() == Some('?') {
                    self.pos += 1;
                    match self.peek() {
                        Some(':') => {
                            self.pos += 1;
                            let inner = self.parse_alt()?;
                            self.expect_char(')')?;
                            return Ok(RegexAst::Group {
                                index: None,
                                inner: Box::new(inner),
                            });
                        }
                        Some('i') => {
                            self.pos += 1;
                            if self.peek() == Some(')') {
                                self.pos += 1;
                                self.case_insensitive = true;
                                return Ok(RegexAst::Empty);
                            } else if self.peek() == Some(':') {
                                self.pos += 1;
                                self.case_insensitive = true;
                                let inner = self.parse_alt()?;
                                self.expect_char(')')?;
                                return Ok(RegexAst::Group {
                                    index: None,
                                    inner: Box::new(inner),
                                });
                            }
                            return Err(Hwp2xError::Command(
                                "Unsupported inline regex flag".to_string(),
                            ));
                        }
                        _ => {
                            return Err(Hwp2xError::Command(
                                "Unsupported regex group modifier '(?...'".to_string(),
                            ));
                        }
                    }
                }
                self.group_count += 1;
                let idx = if self.group_count <= MAX_CAPTURE_GROUPS {
                    Some(self.group_count)
                } else {
                    None
                };
                let inner = self.parse_alt()?;
                self.expect_char(')')?;
                Ok(RegexAst::Group {
                    index: idx,
                    inner: Box::new(inner),
                })
            }
            '[' => self.parse_char_class(),
            '\\' => self.parse_escape(),
            '*' | '+' | '?' => Err(Hwp2xError::Command(format!(
                "Dangling quantifier '{ch}' at position {}",
                self.pos
            ))),
            other => {
                self.pos += 1;
                Ok(RegexAst::Matcher(CharMatcher::Exact(other)))
            }
        }
    }

    fn expect_char(&mut self, expected: char) -> Result<()> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(Hwp2xError::Command(format!(
                "Expected '{expected}' in regex at position {}",
                self.pos
            )))
        }
    }

    fn parse_escape(&mut self) -> Result<RegexAst> {
        self.pos += 1; // skip '\'
        let esc = self
            .peek()
            .ok_or_else(|| Hwp2xError::Command("Trailing backslash in regex".to_string()))?;
        self.pos += 1;
        match esc {
            'd' => Ok(RegexAst::Matcher(CharMatcher::Class {
                negated: false,
                items: vec![ClassItem::Digit],
            })),
            'D' => Ok(RegexAst::Matcher(CharMatcher::Class {
                negated: false,
                items: vec![ClassItem::NonDigit],
            })),
            'w' => Ok(RegexAst::Matcher(CharMatcher::Class {
                negated: false,
                items: vec![ClassItem::Word],
            })),
            'W' => Ok(RegexAst::Matcher(CharMatcher::Class {
                negated: false,
                items: vec![ClassItem::NonWord],
            })),
            's' => Ok(RegexAst::Matcher(CharMatcher::Class {
                negated: false,
                items: vec![ClassItem::Space],
            })),
            'S' => Ok(RegexAst::Matcher(CharMatcher::Class {
                negated: false,
                items: vec![ClassItem::NonSpace],
            })),
            'b' => Ok(RegexAst::Assert(AssertKind::WordBoundary)),
            'B' => Ok(RegexAst::Assert(AssertKind::NonWordBoundary)),
            'n' => Ok(RegexAst::Matcher(CharMatcher::Exact('\n'))),
            'r' => Ok(RegexAst::Matcher(CharMatcher::Exact('\r'))),
            't' => Ok(RegexAst::Matcher(CharMatcher::Exact('\t'))),
            other => Ok(RegexAst::Matcher(CharMatcher::Exact(other))),
        }
    }

    fn parse_char_class(&mut self) -> Result<RegexAst> {
        self.pos += 1; // skip '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        while let Some(ch) = self.peek() {
            if ch == ']' && !first {
                self.pos += 1;
                return Ok(RegexAst::Matcher(CharMatcher::Class { negated, items }));
            }
            first = false;
            let item = self.parse_class_item()?;
            if let ClassItem::Single(lo) = item
                && self.peek() == Some('-')
                && self.chars.get(self.pos + 1).is_some_and(|&c| c != ']')
            {
                self.pos += 1; // skip '-'
                let hi_item = self.parse_class_item()?;
                if let ClassItem::Single(hi) = hi_item {
                    if lo > hi {
                        return Err(Hwp2xError::Command(format!(
                            "Invalid reversed character range '{lo}-{hi}'"
                        )));
                    }
                    items.push(ClassItem::Range(lo, hi));
                    continue;
                }
                items.push(ClassItem::Single(lo));
                items.push(ClassItem::Single('-'));
                items.push(hi_item);
                continue;
            }
            items.push(item);
        }
        Err(Hwp2xError::Command(
            "Unterminated character class '[' in regex".to_string(),
        ))
    }

    fn parse_class_item(&mut self) -> Result<ClassItem> {
        let ch = self
            .peek()
            .ok_or_else(|| Hwp2xError::Command("Unterminated character class".to_string()))?;
        if ch == '\\' {
            self.pos += 1;
            let esc = self
                .peek()
                .ok_or_else(|| Hwp2xError::Command("Trailing escape in class".to_string()))?;
            self.pos += 1;
            Ok(match esc {
                'd' => ClassItem::Digit,
                'D' => ClassItem::NonDigit,
                'w' => ClassItem::Word,
                'W' => ClassItem::NonWord,
                's' => ClassItem::Space,
                'S' => ClassItem::NonSpace,
                'n' => ClassItem::Single('\n'),
                'r' => ClassItem::Single('\r'),
                't' => ClassItem::Single('\t'),
                other => ClassItem::Single(other),
            })
        } else {
            self.pos += 1;
            Ok(ClassItem::Single(ch))
        }
    }

    fn parse_quantifier(&mut self, atom: RegexAst) -> Result<RegexAst> {
        let Some(ch) = self.peek() else {
            return Ok(atom);
        };
        let (min, max) = match ch {
            '*' => {
                self.pos += 1;
                (0, None)
            }
            '+' => {
                self.pos += 1;
                (1, None)
            }
            '?' => {
                self.pos += 1;
                (0, Some(1))
            }
            '{' => {
                let save_pos = self.pos;
                if let Some(bounds) = self.try_parse_braced_quantifier()? {
                    bounds
                } else {
                    self.pos = save_pos;
                    return Ok(atom);
                }
            }
            _ => return Ok(atom),
        };
        let lazy = if self.peek() == Some('?') {
            self.pos += 1;
            true
        } else {
            false
        };
        Ok(RegexAst::Repeat {
            inner: Box::new(atom),
            min,
            max,
            lazy,
        })
    }

    fn try_parse_braced_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>> {
        self.pos += 1; // skip '{'
        let Some(min) = self.parse_uint() else {
            return Ok(None);
        };
        let max = if self.peek() == Some(',') {
            self.pos += 1;
            if self.peek() == Some('}') {
                None
            } else {
                let Some(hi) = self.parse_uint() else {
                    return Ok(None);
                };
                if hi < min {
                    return Err(Hwp2xError::Command(format!(
                        "Invalid regex quantifier {{{min},{hi}}}"
                    )));
                }
                Some(hi)
            }
        } else {
            Some(min)
        };
        if self.peek() != Some('}') {
            return Ok(None);
        }
        self.pos += 1;
        if min > BoundedRegex::MAX_REPEAT || max.is_some_and(|m| m > BoundedRegex::MAX_REPEAT) {
            return Err(Hwp2xError::Command(format!(
                "Regex repetition count exceeds bounded limit {}",
                BoundedRegex::MAX_REPEAT
            )));
        }
        Ok(Some((min, max)))
    }

    fn parse_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<usize>().ok()
    }
}

struct VmCompiler {
    states: Vec<VmState>,
}

impl VmCompiler {
    fn new() -> Self {
        Self {
            states: Vec::with_capacity(64),
        }
    }

    fn push(&mut self, state: VmState) -> Result<usize> {
        if self.states.len() >= BoundedRegex::MAX_STATES {
            return Err(Hwp2xError::Command(format!(
                "Compiled regex NFA exceeds bounded state limit {}",
                BoundedRegex::MAX_STATES
            )));
        }
        let id = self.states.len();
        self.states.push(state);
        Ok(id)
    }

    fn compile(&mut self, ast: &RegexAst) -> Result<(usize, usize)> {
        match ast {
            RegexAst::Empty => {
                let id = self.push(VmState::Jump(0))?;
                Ok((id, id))
            }
            RegexAst::Matcher(m) => {
                let end = self.push(VmState::Jump(0))?;
                let start = self.push(VmState::Char(m.clone(), end))?;
                Ok((start, end))
            }
            RegexAst::Assert(kind) => {
                let end = self.push(VmState::Jump(0))?;
                let start = self.push(VmState::Assert(*kind, end))?;
                Ok((start, end))
            }
            RegexAst::Concat(items) => {
                if items.is_empty() {
                    return self.compile(&RegexAst::Empty);
                }
                let (first_s, mut prev_e) = self.compile(&items[0])?;
                for item in &items[1..] {
                    let (s, e) = self.compile(item)?;
                    self.states[prev_e] = VmState::Jump(s);
                    prev_e = e;
                }
                Ok((first_s, prev_e))
            }
            RegexAst::Alt(branches) => {
                if branches.is_empty() {
                    return self.compile(&RegexAst::Empty);
                }
                let join = self.push(VmState::Jump(0))?;
                let mut compiled = Vec::with_capacity(branches.len());
                for b in branches {
                    let (s, e) = self.compile(b)?;
                    self.states[e] = VmState::Jump(join);
                    compiled.push(s);
                }
                let Some((&last, rest)) = compiled.split_last() else {
                    return self.compile(&RegexAst::Empty);
                };
                let mut head = last;
                for &s in rest.iter().rev() {
                    head = self.push(VmState::Split(s, head))?;
                }
                Ok((head, join))
            }
            RegexAst::Group { index, inner } => {
                let (s, e) = self.compile(inner)?;
                if let Some(g) = index {
                    let open_slot = g * 2;
                    let close_slot = g * 2 + 1;
                    let after = self.push(VmState::Jump(0))?;
                    let save_close = self.push(VmState::Save(close_slot, after))?;
                    self.states[e] = VmState::Jump(save_close);
                    let save_open = self.push(VmState::Save(open_slot, s))?;
                    Ok((save_open, after))
                } else {
                    Ok((s, e))
                }
            }
            RegexAst::Repeat {
                inner,
                min,
                max,
                lazy,
            } => {
                let mut fragments: Vec<(usize, usize)> = Vec::new();
                for _ in 0..*min {
                    fragments.push(self.compile(inner)?);
                }
                match max {
                    None => {
                        // Zero-or-more tail
                        let (s, e) = self.compile(inner)?;
                        let out = self.push(VmState::Jump(0))?;
                        let split = if *lazy {
                            self.push(VmState::Split(out, s))?
                        } else {
                            self.push(VmState::Split(s, out))?
                        };
                        self.states[e] = VmState::Jump(split);
                        fragments.push((split, out));
                    }
                    Some(hi) => {
                        for _ in *min..*hi {
                            let (s, e) = self.compile(inner)?;
                            let out = self.push(VmState::Jump(0))?;
                            self.states[e] = VmState::Jump(out);
                            let split = if *lazy {
                                self.push(VmState::Split(out, s))?
                            } else {
                                self.push(VmState::Split(s, out))?
                            };
                            fragments.push((split, out));
                        }
                    }
                }
                if fragments.is_empty() {
                    return self.compile(&RegexAst::Empty);
                }
                let (first_s, mut prev_e) = fragments[0];
                for &(s, e) in &fragments[1..] {
                    self.states[prev_e] = VmState::Jump(s);
                    prev_e = e;
                }
                Ok((first_s, prev_e))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Split-Run Segment Matching Engine (`find_all`)
// ---------------------------------------------------------------------------

enum CompiledMatcher {
    Literal {
        query_chars: Vec<char>,
        case_sensitive: bool,
    },
    Regex(BoundedRegex),
    Choseong {
        query_choseong: Vec<char>,
    },
}

impl CompiledMatcher {
    fn compile(opts: &FindOptions) -> Result<Self> {
        if opts.query.is_empty() {
            return Err(Hwp2xError::Command(
                "Find query must not be empty".to_string(),
            ));
        }
        match opts.mode {
            FindMode::Literal => {
                let query_chars: Vec<char> = if opts.case_sensitive {
                    opts.query.chars().collect()
                } else {
                    opts.query.chars().map(to_lower_single).collect()
                };
                Ok(Self::Literal {
                    query_chars,
                    case_sensitive: opts.case_sensitive,
                })
            }
            FindMode::Regex => {
                let re = BoundedRegex::compile(&opts.query, !opts.case_sensitive)?;
                Ok(Self::Regex(re))
            }
            FindMode::Choseong => {
                let query_choseong: Vec<char> =
                    opts.query.chars().map(char_to_choseong_key).collect();
                Ok(Self::Choseong { query_choseong })
            }
        }
    }

    fn find_in_chars(&self, chars: &[char], whole_word: bool) -> Vec<RawSpanMatch> {
        let mut raw = match self {
            Self::Literal {
                query_chars,
                case_sensitive,
            } => find_literal_matches(chars, query_chars, *case_sensitive),
            Self::Regex(re) => re
                .find_all_chars(chars)
                .into_iter()
                .map(|m| {
                    let captures = m
                        .groups
                        .into_iter()
                        .map(|opt| opt.map(|(a, b)| chars[a..b].iter().collect()))
                        .collect();
                    RawSpanMatch {
                        start: m.start,
                        end: m.end,
                        captures,
                    }
                })
                .collect(),
            Self::Choseong { query_choseong } => {
                let text_keys: Vec<char> =
                    chars.iter().copied().map(char_to_choseong_key).collect();
                find_literal_matches(&text_keys, query_choseong, true)
                    .into_iter()
                    .map(|mut m| {
                        let matched: String = chars[m.start..m.end].iter().collect();
                        m.captures = vec![Some(matched)];
                        m
                    })
                    .collect()
            }
        };

        if whole_word {
            raw.retain(|m| is_whole_word_span(chars, m.start, m.end));
        }
        raw
    }
}

#[derive(Debug, Clone)]
struct RawSpanMatch {
    start: usize,
    end: usize,
    captures: Vec<Option<String>>,
}

fn find_literal_matches(
    haystack: &[char],
    needle: &[char],
    case_sensitive: bool,
) -> Vec<RawSpanMatch> {
    let mut out = Vec::new();
    let n_len = needle.len();
    if n_len == 0 || n_len > haystack.len() {
        return out;
    }
    let mut i = 0usize;
    while i + n_len <= haystack.len() {
        let matched = if case_sensitive {
            haystack[i..i + n_len] == needle[..]
        } else {
            haystack[i..i + n_len]
                .iter()
                .zip(needle.iter())
                .all(|(&a, &b)| to_lower_single(a) == b)
        };
        if matched {
            let text: String = haystack[i..i + n_len].iter().collect();
            out.push(RawSpanMatch {
                start: i,
                end: i + n_len,
                captures: vec![Some(text)],
            });
            i += n_len;
        } else {
            i += 1;
        }
    }
    out
}

/// Flattened contiguous run of pure text (`control.is_none()`) inside a paragraph.
struct TextSegment {
    run_start: usize,
    run_end: usize,
    para_char_base: usize,
    chars: Vec<char>,
    char_byte_offsets: Vec<usize>,
    char_shapes: Vec<u16>,
}

fn extract_text_segments(para: &Paragraph) -> Vec<TextSegment> {
    let mut segments = Vec::new();
    let mut run_idx = 0usize;
    let mut para_char_cursor = 0usize;

    while run_idx < para.runs.len() {
        if para.runs[run_idx].control.is_some() {
            run_idx += 1;
            continue;
        }
        let seg_start = run_idx;
        let base_char = para_char_cursor;
        let mut chars = Vec::new();
        let mut byte_offsets = Vec::new();
        let mut shapes = Vec::new();
        let mut byte_cursor = 0usize;

        while run_idx < para.runs.len() && para.runs[run_idx].control.is_none() {
            let run = &para.runs[run_idx];
            for ch in run.text.chars() {
                byte_offsets.push(byte_cursor);
                chars.push(ch);
                shapes.push(run.char_shape_id);
                byte_cursor += ch.len_utf8();
                para_char_cursor += 1;
            }
            run_idx += 1;
        }
        byte_offsets.push(byte_cursor);

        if !chars.is_empty() {
            segments.push(TextSegment {
                run_start: seg_start,
                run_end: run_idx,
                para_char_base: base_char,
                chars,
                char_byte_offsets: byte_offsets,
                char_shapes: shapes,
            });
        }
    }
    segments
}

fn span_matches_style_filter(
    doc_info: &DocInfo,
    filter: &StyleFilter,
    char_shapes: &[u16],
    start: usize,
    end: usize,
) -> bool {
    if start >= end {
        return false;
    }
    let mut last_checked: Option<u16> = None;
    for &cs_id in &char_shapes[start..end] {
        if last_checked == Some(cs_id) {
            continue;
        }
        let cs = doc_info.char_shape(cs_id);
        if !filter.matches(doc_info, &cs) {
            return false;
        }
        last_checked = Some(cs_id);
    }
    true
}

/// Finds all matches across `doc` honoring [`FindOptions`] (literal, case-insensitive,
/// whole-word, Hangul Choseong, `BoundedRegex` with captures, `StyleFilter`, and `FindScope`),
/// seamlessly matching even across split [`Run`] boundaries!
pub fn find_all(doc: &Document, opts: &FindOptions) -> Result<Vec<FindMatch>> {
    if opts.query.is_empty() {
        return Ok(Vec::new());
    }
    let matcher = CompiledMatcher::compile(opts)?;
    let mut results = Vec::new();
    let max_matches = opts.max_matches.unwrap_or(usize::MAX);

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        // 1. Body paragraphs + nested inline controls (tables, footnotes, textboxes)
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            if results.len() >= max_matches {
                return Ok(results);
            }
            if opts.scope.body {
                collect_matches_in_para(
                    &doc.doc_info,
                    para,
                    &MatchLocation::Body {
                        section: sec_idx,
                        paragraph: p_idx,
                    },
                    &matcher,
                    opts,
                    &mut results,
                    max_matches,
                );
            }
            collect_matches_in_controls(
                &doc.doc_info,
                para,
                sec_idx,
                p_idx,
                &matcher,
                opts,
                &mut results,
                max_matches,
            );
        }

        // 2. Headers
        if opts.scope.headers {
            for (h_idx, hdr) in sec.headers.iter().enumerate() {
                for (p_idx, para) in hdr.paragraphs.iter().enumerate() {
                    if results.len() >= max_matches {
                        return Ok(results);
                    }
                    collect_matches_in_para(
                        &doc.doc_info,
                        para,
                        &MatchLocation::Header {
                            section: sec_idx,
                            header_index: h_idx,
                            paragraph: p_idx,
                        },
                        &matcher,
                        opts,
                        &mut results,
                        max_matches,
                    );
                }
            }
        }

        // 3. Footers
        if opts.scope.footers {
            for (f_idx, ftr) in sec.footers.iter().enumerate() {
                for (p_idx, para) in ftr.paragraphs.iter().enumerate() {
                    if results.len() >= max_matches {
                        return Ok(results);
                    }
                    collect_matches_in_para(
                        &doc.doc_info,
                        para,
                        &MatchLocation::Footer {
                            section: sec_idx,
                            footer_index: f_idx,
                            paragraph: p_idx,
                        },
                        &matcher,
                        opts,
                        &mut results,
                        max_matches,
                    );
                }
            }
        }
    }

    Ok(results)
}

#[allow(clippy::too_many_arguments)]
fn collect_matches_in_controls(
    doc_info: &DocInfo,
    para: &Paragraph,
    sec_idx: usize,
    p_idx: usize,
    matcher: &CompiledMatcher,
    opts: &FindOptions,
    results: &mut Vec<FindMatch>,
    max_matches: usize,
) {
    let mut table_index = 0usize;
    let mut footnote_index = 0usize;
    let mut textbox_index = 0usize;

    for run in &para.runs {
        if results.len() >= max_matches {
            return;
        }
        let Some(ctrl) = &run.control else {
            continue;
        };
        match ctrl {
            InlineControl::Table(table) => {
                if opts.scope.tables {
                    collect_matches_in_table(
                        doc_info,
                        table,
                        sec_idx,
                        p_idx,
                        table_index,
                        matcher,
                        opts,
                        results,
                        max_matches,
                    );
                }
                table_index += 1;
            }
            InlineControl::Footnote(fn_obj) => {
                if opts.scope.footnotes {
                    for (np_idx, np) in fn_obj.paragraphs.iter().enumerate() {
                        if results.len() >= max_matches {
                            return;
                        }
                        collect_matches_in_para(
                            doc_info,
                            np,
                            &MatchLocation::Footnote {
                                section: sec_idx,
                                paragraph: p_idx,
                                footnote_index,
                                note_paragraph: np_idx,
                                is_endnote: fn_obj.is_endnote,
                            },
                            matcher,
                            opts,
                            results,
                            max_matches,
                        );
                    }
                }
                footnote_index += 1;
            }
            InlineControl::TextBox(tb) => {
                if opts.scope.text_boxes {
                    for (bp_idx, bp) in tb.paragraphs.iter().enumerate() {
                        if results.len() >= max_matches {
                            return;
                        }
                        collect_matches_in_para(
                            doc_info,
                            bp,
                            &MatchLocation::TextBox {
                                section: sec_idx,
                                paragraph: p_idx,
                                textbox_index,
                                box_paragraph: bp_idx,
                            },
                            matcher,
                            opts,
                            results,
                            max_matches,
                        );
                    }
                }
                textbox_index += 1;
            }
            InlineControl::Shape(sh) => {
                if opts.scope.text_boxes {
                    for (bp_idx, bp) in sh.paragraphs.iter().enumerate() {
                        if results.len() >= max_matches {
                            return;
                        }
                        collect_matches_in_para(
                            doc_info,
                            bp,
                            &MatchLocation::TextBox {
                                section: sec_idx,
                                paragraph: p_idx,
                                textbox_index,
                                box_paragraph: bp_idx,
                            },
                            matcher,
                            opts,
                            results,
                            max_matches,
                        );
                    }
                }
                textbox_index += 1;
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_matches_in_table(
    doc_info: &DocInfo,
    table: &Table,
    sec_idx: usize,
    p_idx: usize,
    table_index: usize,
    matcher: &CompiledMatcher,
    opts: &FindOptions,
    results: &mut Vec<FindMatch>,
    max_matches: usize,
) {
    for (r_idx, row) in table.rows.iter().enumerate() {
        for cell in &row.cells {
            let c_idx = usize::from(cell.col);
            for (cp_idx, cp) in cell.paragraphs.iter().enumerate() {
                if results.len() >= max_matches {
                    return;
                }
                collect_matches_in_para(
                    doc_info,
                    cp,
                    &MatchLocation::TableCell {
                        section: sec_idx,
                        paragraph: p_idx,
                        table_index,
                        row: r_idx,
                        col: c_idx,
                        cell_paragraph: cp_idx,
                    },
                    matcher,
                    opts,
                    results,
                    max_matches,
                );
                // Recurse into nested tables inside cell paragraphs.
                for run in &cp.runs {
                    if let Some(InlineControl::Table(nested)) = &run.control {
                        collect_matches_in_table(
                            doc_info,
                            nested,
                            sec_idx,
                            p_idx,
                            table_index,
                            matcher,
                            opts,
                            results,
                            max_matches,
                        );
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_matches_in_para(
    doc_info: &DocInfo,
    para: &Paragraph,
    location: &MatchLocation,
    matcher: &CompiledMatcher,
    opts: &FindOptions,
    results: &mut Vec<FindMatch>,
    max_matches: usize,
) {
    let segments = extract_text_segments(para);
    for seg in &segments {
        let raw_matches = matcher.find_in_chars(&seg.chars, opts.whole_word);
        for rm in raw_matches {
            if results.len() >= max_matches {
                return;
            }
            if let Some(ref filter) = opts.style_filter
                && !span_matches_style_filter(doc_info, filter, &seg.char_shapes, rm.start, rm.end)
            {
                continue;
            }
            let matched_text: String = seg.chars[rm.start..rm.end].iter().collect();
            let start_cs = seg.char_shapes.get(rm.start).copied().unwrap_or(0);
            results.push(FindMatch {
                location: location.clone(),
                char_start: seg.para_char_base + rm.start,
                char_end: seg.para_char_base + rm.end,
                byte_start: seg.char_byte_offsets[rm.start],
                byte_end: seg.char_byte_offsets[rm.end],
                matched_text,
                captures: rm.captures,
                start_char_shape_id: start_cs,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Style-Preserving Split-Run Atomic Replacement (`replace_all`)
// ---------------------------------------------------------------------------

/// Replaces all matches of `opts` in `core` according to `spec`, preserving original run
/// formatting (even across split runs!), optionally applying [`ReplaceSpec::format_override`],
/// and committing ALL replacements as a **single atomic Undo transaction**.
///
/// If zero matches are found, `DocumentCore` revision and undo history remain unchanged.
pub fn replace_all(
    core: &mut DocumentCore,
    opts: &FindOptions,
    spec: &ReplaceSpec,
) -> Result<ReplaceReport> {
    if opts.query.is_empty() {
        return Ok(ReplaceReport {
            matches_found: 0,
            replacements_made: 0,
            affected_locations: Vec::new(),
            revision_after: core.revision(),
        });
    }

    let matcher = CompiledMatcher::compile(opts)?;
    let expand_captures = spec.expand_captures && opts.mode == FindMode::Regex;

    // Clone and apply on probe so zero-match calls never push an empty undo frame.
    let mut probe = core.document().clone();
    let mut replacements_made = 0usize;
    let mut affected_locations = Vec::new();
    let max_matches = opts.max_matches.unwrap_or(usize::MAX);

    let mut doc_info = std::mem::take(&mut probe.doc_info);
    let override_font_id = spec
        .format_override
        .as_ref()
        .and_then(|m| m.font_name.as_deref())
        .map(|name| intern_font(&mut doc_info, name));

    for (sec_idx, sec) in probe.sections.iter_mut().enumerate() {
        // 1. Body & inline controls
        for (p_idx, para) in sec.paragraphs.iter_mut().enumerate() {
            if replacements_made >= max_matches {
                break;
            }
            if opts.scope.body {
                let loc = MatchLocation::Body {
                    section: sec_idx,
                    paragraph: p_idx,
                };
                let count = replace_in_para(
                    &mut doc_info,
                    para,
                    &matcher,
                    opts,
                    spec,
                    expand_captures,
                    override_font_id,
                    max_matches - replacements_made,
                );
                if count > 0 {
                    replacements_made += count;
                    affected_locations.push(loc);
                }
            }
            replace_in_controls(
                &mut doc_info,
                para,
                sec_idx,
                p_idx,
                &matcher,
                opts,
                spec,
                expand_captures,
                override_font_id,
                &mut replacements_made,
                &mut affected_locations,
                max_matches,
            );
        }

        // 2. Headers
        if opts.scope.headers {
            for (h_idx, hdr) in sec.headers.iter_mut().enumerate() {
                for (p_idx, para) in hdr.paragraphs.iter_mut().enumerate() {
                    if replacements_made >= max_matches {
                        break;
                    }
                    let count = replace_in_para(
                        &mut doc_info,
                        para,
                        &matcher,
                        opts,
                        spec,
                        expand_captures,
                        override_font_id,
                        max_matches - replacements_made,
                    );
                    if count > 0 {
                        replacements_made += count;
                        affected_locations.push(MatchLocation::Header {
                            section: sec_idx,
                            header_index: h_idx,
                            paragraph: p_idx,
                        });
                    }
                }
            }
        }

        // 3. Footers
        if opts.scope.footers {
            for (f_idx, ftr) in sec.footers.iter_mut().enumerate() {
                for (p_idx, para) in ftr.paragraphs.iter_mut().enumerate() {
                    if replacements_made >= max_matches {
                        break;
                    }
                    let count = replace_in_para(
                        &mut doc_info,
                        para,
                        &matcher,
                        opts,
                        spec,
                        expand_captures,
                        override_font_id,
                        max_matches - replacements_made,
                    );
                    if count > 0 {
                        replacements_made += count;
                        affected_locations.push(MatchLocation::Footer {
                            section: sec_idx,
                            footer_index: f_idx,
                            paragraph: p_idx,
                        });
                    }
                }
            }
        }
    }

    probe.doc_info = doc_info;

    if replacements_made == 0 {
        return Ok(ReplaceReport {
            matches_found: 0,
            replacements_made: 0,
            affected_locations: Vec::new(),
            revision_after: core.revision(),
        });
    }

    let label = format!("ReplaceAll({})", opts.query);
    commit_editing_mutation(core, &label, DirtyRegion::Full, |doc| {
        *doc = probe;
        Ok(())
    })?;

    Ok(ReplaceReport {
        matches_found: replacements_made,
        replacements_made,
        affected_locations,
        revision_after: core.revision(),
    })
}

#[allow(clippy::too_many_arguments)]
fn replace_in_controls(
    doc_info: &mut DocInfo,
    para: &mut Paragraph,
    sec_idx: usize,
    p_idx: usize,
    matcher: &CompiledMatcher,
    opts: &FindOptions,
    spec: &ReplaceSpec,
    expand_captures: bool,
    override_font_id: Option<u16>,
    replacements_made: &mut usize,
    affected_locations: &mut Vec<MatchLocation>,
    max_matches: usize,
) {
    let mut table_index = 0usize;
    let mut footnote_index = 0usize;
    let mut textbox_index = 0usize;

    for run in &mut para.runs {
        if *replacements_made >= max_matches {
            return;
        }
        let Some(ctrl) = &mut run.control else {
            continue;
        };
        match ctrl {
            InlineControl::Table(table) => {
                if opts.scope.tables {
                    replace_in_table(
                        doc_info,
                        table,
                        sec_idx,
                        p_idx,
                        table_index,
                        matcher,
                        opts,
                        spec,
                        expand_captures,
                        override_font_id,
                        replacements_made,
                        affected_locations,
                        max_matches,
                    );
                }
                table_index += 1;
            }
            InlineControl::Footnote(fn_obj) => {
                if opts.scope.footnotes {
                    let is_endnote = fn_obj.is_endnote;
                    for (np_idx, np) in fn_obj.paragraphs.iter_mut().enumerate() {
                        if *replacements_made >= max_matches {
                            return;
                        }
                        let count = replace_in_para(
                            doc_info,
                            np,
                            matcher,
                            opts,
                            spec,
                            expand_captures,
                            override_font_id,
                            max_matches - *replacements_made,
                        );
                        if count > 0 {
                            *replacements_made += count;
                            affected_locations.push(MatchLocation::Footnote {
                                section: sec_idx,
                                paragraph: p_idx,
                                footnote_index,
                                note_paragraph: np_idx,
                                is_endnote,
                            });
                        }
                    }
                }
                footnote_index += 1;
            }
            InlineControl::TextBox(tb) => {
                if opts.scope.text_boxes {
                    for (bp_idx, bp) in tb.paragraphs.iter_mut().enumerate() {
                        if *replacements_made >= max_matches {
                            return;
                        }
                        let count = replace_in_para(
                            doc_info,
                            bp,
                            matcher,
                            opts,
                            spec,
                            expand_captures,
                            override_font_id,
                            max_matches - *replacements_made,
                        );
                        if count > 0 {
                            *replacements_made += count;
                            affected_locations.push(MatchLocation::TextBox {
                                section: sec_idx,
                                paragraph: p_idx,
                                textbox_index,
                                box_paragraph: bp_idx,
                            });
                        }
                    }
                }
                textbox_index += 1;
            }
            InlineControl::Shape(sh) => {
                if opts.scope.text_boxes {
                    for (bp_idx, bp) in sh.paragraphs.iter_mut().enumerate() {
                        if *replacements_made >= max_matches {
                            return;
                        }
                        let count = replace_in_para(
                            doc_info,
                            bp,
                            matcher,
                            opts,
                            spec,
                            expand_captures,
                            override_font_id,
                            max_matches - *replacements_made,
                        );
                        if count > 0 {
                            *replacements_made += count;
                            affected_locations.push(MatchLocation::TextBox {
                                section: sec_idx,
                                paragraph: p_idx,
                                textbox_index,
                                box_paragraph: bp_idx,
                            });
                        }
                    }
                }
                textbox_index += 1;
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn replace_in_table(
    doc_info: &mut DocInfo,
    table: &mut Table,
    sec_idx: usize,
    p_idx: usize,
    table_index: usize,
    matcher: &CompiledMatcher,
    opts: &FindOptions,
    spec: &ReplaceSpec,
    expand_captures: bool,
    override_font_id: Option<u16>,
    replacements_made: &mut usize,
    affected_locations: &mut Vec<MatchLocation>,
    max_matches: usize,
) {
    for (r_idx, row) in table.rows.iter_mut().enumerate() {
        for cell in &mut row.cells {
            let c_idx = usize::from(cell.col);
            for (cp_idx, cp) in cell.paragraphs.iter_mut().enumerate() {
                if *replacements_made >= max_matches {
                    return;
                }
                let count = replace_in_para(
                    doc_info,
                    cp,
                    matcher,
                    opts,
                    spec,
                    expand_captures,
                    override_font_id,
                    max_matches - *replacements_made,
                );
                if count > 0 {
                    *replacements_made += count;
                    affected_locations.push(MatchLocation::TableCell {
                        section: sec_idx,
                        paragraph: p_idx,
                        table_index,
                        row: r_idx,
                        col: c_idx,
                        cell_paragraph: cp_idx,
                    });
                }
                for run in &mut cp.runs {
                    if let Some(InlineControl::Table(nested)) = &mut run.control {
                        replace_in_table(
                            doc_info,
                            nested,
                            sec_idx,
                            p_idx,
                            table_index,
                            matcher,
                            opts,
                            spec,
                            expand_captures,
                            override_font_id,
                            replacements_made,
                            affected_locations,
                            max_matches,
                        );
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn replace_in_para(
    doc_info: &mut DocInfo,
    para: &mut Paragraph,
    matcher: &CompiledMatcher,
    opts: &FindOptions,
    spec: &ReplaceSpec,
    expand_captures: bool,
    override_font_id: Option<u16>,
    remaining_budget: usize,
) -> usize {
    if remaining_budget == 0 {
        return 0;
    }
    let segments = extract_text_segments(para);
    if segments.is_empty() {
        return 0;
    }

    let mut total_replaced = 0usize;
    let mut new_runs: Vec<Run> = Vec::with_capacity(para.runs.len());
    let mut orig_cursor = 0usize;

    for seg in &segments {
        // Copy any intervening runs (e.g. inline controls or empty text runs) untouched.
        while orig_cursor < seg.run_start {
            new_runs.push(para.runs[orig_cursor].clone());
            orig_cursor += 1;
        }

        let budget_left = remaining_budget.saturating_sub(total_replaced);
        let mut accepted: Vec<RawSpanMatch> = Vec::new();
        if budget_left > 0 {
            for rm in matcher.find_in_chars(&seg.chars, opts.whole_word) {
                if accepted.len() >= budget_left {
                    break;
                }
                if let Some(ref filter) = opts.style_filter
                    && !span_matches_style_filter(
                        doc_info,
                        filter,
                        &seg.char_shapes,
                        rm.start,
                        rm.end,
                    )
                {
                    continue;
                }
                accepted.push(rm);
            }
        }

        if accepted.is_empty() {
            for r in &para.runs[seg.run_start..seg.run_end] {
                new_runs.push(r.clone());
            }
            orig_cursor = seg.run_end;
            continue;
        }

        // Rebuild runs for this segment preserving prefix/suffix CharShapes and applying
        // optional format overrides to replaced spans.
        let mut rebuilt: Vec<Run> = Vec::new();
        let mut pos = 0usize;

        for rm in &accepted {
            if rm.start > pos {
                push_char_slice_as_runs(
                    &mut rebuilt,
                    &seg.chars[pos..rm.start],
                    &seg.char_shapes[pos..rm.start],
                );
            }
            let base_cs = seg.char_shapes.get(rm.start).copied().unwrap_or(0);
            let target_cs = if let Some(ref mods) = spec.format_override {
                let mut cs = doc_info.char_shape(base_cs);
                apply_format_override(&mut cs, mods, override_font_id);
                intern_char_shape(doc_info, cs)
            } else {
                base_cs
            };
            let repl_text = if expand_captures {
                BoundedRegex::expand_replacement(&spec.replacement, &rm.captures)
            } else {
                spec.replacement.clone()
            };
            if !repl_text.is_empty() {
                push_run_coalesced(&mut rebuilt, target_cs, &repl_text);
            }
            pos = rm.end;
            total_replaced += 1;
        }
        if pos < seg.chars.len() {
            push_char_slice_as_runs(&mut rebuilt, &seg.chars[pos..], &seg.char_shapes[pos..]);
        }

        new_runs.extend(rebuilt);
        orig_cursor = seg.run_end;
    }

    while orig_cursor < para.runs.len() {
        new_runs.push(para.runs[orig_cursor].clone());
        orig_cursor += 1;
    }

    if total_replaced > 0 {
        if new_runs.is_empty() {
            let cs = para.runs.first().map(|r| r.char_shape_id).unwrap_or(0);
            new_runs.push(Run::text(cs, ""));
        }
        para.runs = new_runs;
        para.line_segs.clear();
    }

    total_replaced
}

fn push_char_slice_as_runs(out: &mut Vec<Run>, chars: &[char], shapes: &[u16]) {
    let mut i = 0usize;
    while i < chars.len() {
        let cs = shapes[i];
        let mut s = String::new();
        while i < chars.len() && shapes[i] == cs {
            s.push(chars[i]);
            i += 1;
        }
        push_run_coalesced(out, cs, &s);
    }
}

fn push_run_coalesced(out: &mut Vec<Run>, cs: u16, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.control.is_none()
        && last.char_shape_id == cs
    {
        last.text.push_str(text);
        return;
    }
    out.push(Run::text(cs, text));
}

fn apply_format_override(cs: &mut CharShape, mods: &CharFormatMods, font_id: Option<u16>) {
    if let Some(b) = mods.bold {
        cs.bold = b;
    }
    if let Some(it) = mods.italic {
        cs.italic = it;
    }
    if let Some(u) = mods.underline {
        cs.underline = u;
    }
    if let Some(s) = mods.strikeout {
        cs.strikeout = s;
    }
    if let Some(sup) = mods.superscript {
        cs.superscript = sup;
        if sup {
            cs.subscript = false;
        }
    }
    if let Some(sub) = mods.subscript {
        cs.subscript = sub;
        if sub {
            cs.superscript = false;
        }
    }
    if let Some(fid) = font_id {
        cs.font_ids = [fid; 7];
    }
    if let Some(pt) = mods.font_size_pt {
        cs.base_size = HwpUnit::from_pt(pt.max(1.0));
    }
    if let Some(col) = mods.text_color {
        cs.text_color = col;
    }
    if let Some(sh) = mods.shade_color {
        cs.shade_color = sh;
    }
}

// ---------------------------------------------------------------------------
// Helpers: Hangul Choseong Extraction & Word Boundary Classification
// ---------------------------------------------------------------------------

const CHOSEONG_TABLE: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];

fn char_to_choseong_key(ch: char) -> char {
    let cp = ch as u32;
    if (0xAC00..=0xD7A3).contains(&cp) {
        let idx = ((cp - 0xAC00) / 588) as usize;
        CHOSEONG_TABLE[idx]
    } else {
        to_lower_single(ch)
    }
}

fn to_lower_single(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

fn chars_eq(a: char, b: char, case_insensitive: bool) -> bool {
    if a == b {
        return true;
    }
    if case_insensitive {
        to_lower_single(a) == to_lower_single(b)
    } else {
        false
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_whole_word_span(chars: &[char], start: usize, end: usize) -> bool {
    let left_ok = start == 0 || !is_word_char(chars[start - 1]);
    let right_ok = end >= chars.len() || !is_word_char(chars[end]);
    left_ok && right_ok
}
