//! Cost-based Query Optimizer v3 and revision-tracked inverted/bitmap/spatial index
//! for clean-room HWP documents.
//!
//! Provides:
//! - [`DocumentIndex`]: revision-tracked UTF-8/Hangul trigram inverted index (with `BitSet`
//!   postings), normalized positional token index, field name -> value/location hash map,
//!   style-attribute inverted bitmap index ([`StyleIndex`]), structural [`BitSet`] masks
//!   (`has_table`, `in_table`, `has_equation`, `has_footnote`, `has_picture`, `by_control`),
//!   contiguous `section_ranges`, and optional layout-backed [`SpatialIndex`].
//! - [`BoundedRegex`]: clean-room Thompson NFA regex engine (guaranteed `O(N * M)` time,
//!   immune to catastrophic backtracking / ReDoS) with literal-anchor extraction for
//!   trigram pre-filtering.
//! - [`QueryExpr`] (aliased as [`QueryPredicate`]): composable boolean query AST supporting
//!   text, exact token, bounded regex, phrase/proximity, field, section, table, equation,
//!   control, style-bitmap, page, and spatial bounding-box predicates.
//! - [`QueryPlanner`]: algebraic rewriter (flattening, deduplication, double-negation,
//!   De Morgan pushdown, absorption, contradiction/tautology folding), cost-based
//!   selectivity/cardinality estimator, `u64` POPCNT/TZCNT bitmap intersection, Okapi BM25
//!   (`k1 = 1.2, b = 0.75`) + phrase/proximity scoring, and structured [`ExplainPlan`].

use crate::document_core::DocumentCore;
use crate::document_core::queries::SearchHit;
use crate::model::{Alignment, Document, HeadingKind, InlineControl, Paragraph, UnderlineKind};
use crate::paint::{TextSourceId, TextSourceTable};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

struct QueryTimer {
    #[cfg(not(target_arch = "wasm32"))]
    start: Instant,
}

impl QueryTimer {
    fn start() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            start: Instant::now(),
        }
    }

    fn elapsed_us(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.start.elapsed().as_micros() as u64
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }
}

// ============================================================================
// 1. Compact 64-bit Word BitSet (POPCNT / TZCNT)
// ============================================================================

/// Compact 64-bit word bitset for O(1) structural/style mask checks, SIMD-friendly bitwise ops,
/// and hardware POPCNT/TZCNT iteration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitSet {
    words: Vec<u64>,
    bit_len: usize,
}

impl BitSet {
    pub fn with_len(bit_len: usize) -> Self {
        let word_count = bit_len.div_ceil(64);
        Self {
            words: vec![0u64; word_count],
            bit_len,
        }
    }

    /// Constructs a [`BitSet`] of `bit_len` with every bit in `0..bit_len` set to `1`.
    pub fn all_ones(bit_len: usize) -> Self {
        let word_count = bit_len.div_ceil(64);
        let mut words = vec![u64::MAX; word_count];
        let rem = bit_len % 64;
        if rem != 0
            && let Some(last) = words.last_mut()
        {
            *last = (1u64 << rem) - 1;
        }
        Self { words, bit_len }
    }

    /// Constructs a [`BitSet`] of `bit_len` with all indices in `ids` set.
    pub fn from_sorted_ids(bit_len: usize, ids: &[u32]) -> Self {
        let mut bs = Self::with_len(bit_len);
        for &id in ids {
            bs.set(id as usize);
        }
        bs
    }

    #[inline]
    pub fn set(&mut self, index: usize) {
        if index >= self.bit_len {
            self.bit_len = index + 1;
        }
        let word = index / 64;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1u64 << (index % 64);
    }

    #[inline]
    pub fn clear(&mut self, index: usize) {
        let word = index / 64;
        if word < self.words.len() {
            self.words[word] &= !(1u64 << (index % 64));
        }
    }

    #[inline]
    pub fn contains(&self, index: usize) -> bool {
        let word = index / 64;
        if word >= self.words.len() {
            return false;
        }
        (self.words[word] & (1u64 << (index % 64))) != 0
    }

    /// Word-aligned 64-bit bitwise AND (`self &= other`), zeroing any trailing words beyond `other`.
    #[inline]
    pub fn and_inplace(&mut self, other: &BitSet) {
        let common = self.words.len().min(other.words.len());
        for (dst, &src) in self.words[..common].iter_mut().zip(&other.words[..common]) {
            *dst &= src;
        }
        for dst in &mut self.words[common..] {
            *dst = 0;
        }
    }

    /// Word-aligned 64-bit bitwise OR (`self |= other`), growing if `other` is wider.
    #[inline]
    pub fn or_inplace(&mut self, other: &BitSet) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        if other.bit_len > self.bit_len {
            self.bit_len = other.bit_len;
        }
        for (dst, &src) in self.words.iter_mut().zip(&other.words) {
            *dst |= src;
        }
    }

    /// Word-aligned 64-bit bitwise AND-NOT (`self &= !other`), clearing all bits set in `other`.
    #[inline]
    pub fn andnot_inplace(&mut self, other: &BitSet) {
        let common = self.words.len().min(other.words.len());
        for (dst, &src) in self.words[..common].iter_mut().zip(&other.words[..common]) {
            *dst &= !src;
        }
    }

    /// Counts all set bits using hardware POPCNT (`u64::count_ones`).
    #[inline]
    pub fn count_ones(&self) -> usize {
        let mut total = 0usize;
        for &w in &self.words {
            total += w.count_ones() as usize;
        }
        total
    }

    /// Returns `true` if no bits are set.
    #[inline]
    pub fn is_all_zero(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    /// Returns a fast TZCNT/Kernighan bit-clearing iterator over all set bit indices in ascending order.
    #[inline]
    pub fn iter_ones(&self) -> BitSetOnesIter<'_> {
        let current_word = self.words.first().copied().unwrap_or(0);
        BitSetOnesIter {
            words: &self.words,
            word_idx: 0,
            current_word,
        }
    }

    /// Exposes the underlying 64-bit word slice.
    #[inline]
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.bit_len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bit_len == 0
    }

    /// Materializes all set bit indices as a strictly ascending `Vec<u32>`.
    pub fn to_sorted_ids(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.count_ones());
        for idx in self.iter_ones() {
            out.push(idx as u32);
        }
        out
    }
}

/// Fast set-bit iterator over a [`BitSet`] using `trailing_zeros()` (TZCNT) and
/// Kernighan's `word &= word - 1` lowest-set-bit clearing.
#[derive(Debug, Clone)]
pub struct BitSetOnesIter<'a> {
    words: &'a [u64],
    word_idx: usize,
    current_word: u64,
}

impl Iterator for BitSetOnesIter<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        while self.current_word == 0 {
            self.word_idx += 1;
            if self.word_idx >= self.words.len() {
                return None;
            }
            self.current_word = self.words[self.word_idx];
        }
        let tz = self.current_word.trailing_zeros() as usize;
        // Kernighan bit-clear: clear lowest set bit in O(1)
        self.current_word &= self.current_word - 1;
        Some((self.word_idx << 6) + tz)
    }
}

impl std::iter::FusedIterator for BitSetOnesIter<'_> {}

// ============================================================================
// 2. Clean-Room Bounded Thompson NFA Regex Engine (ReDoS-Immune)
// ============================================================================

/// Error returned when compiling an invalid or overly complex regex pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegexError {
    pub message: String,
    pub position: usize,
}

impl std::fmt::Display for RegexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "regex error at char {}: {}", self.position, self.message)
    }
}

impl std::error::Error for RegexError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CharMatcher {
    Any,
    Literal(char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

impl CharMatcher {
    #[inline]
    fn matches(&self, ch: char, case_insensitive: bool) -> bool {
        let eq_char = |a: char, b: char| -> bool {
            if a == b {
                return true;
            }
            if case_insensitive {
                a.to_lowercase().eq(b.to_lowercase())
            } else {
                false
            }
        };
        match self {
            Self::Any => ch != '\n',
            Self::Literal(c) => eq_char(ch, *c),
            Self::Digit => ch.is_ascii_digit(),
            Self::NotDigit => !ch.is_ascii_digit(),
            Self::Word => ch.is_alphanumeric() || ch == '_',
            Self::NotWord => !(ch.is_alphanumeric() || ch == '_'),
            Self::Space => ch.is_whitespace(),
            Self::NotSpace => !ch.is_whitespace(),
            Self::Class { negated, items } => {
                let mut matched = false;
                for item in items {
                    let hit = match item {
                        ClassItem::Single(c) => eq_char(ch, *c),
                        ClassItem::Range(lo, hi) => {
                            if case_insensitive {
                                let ch_l = ch.to_lowercase().next().unwrap_or(ch);
                                let lo_l = lo.to_lowercase().next().unwrap_or(*lo);
                                let hi_l = hi.to_lowercase().next().unwrap_or(*hi);
                                (ch >= *lo && ch <= *hi) || (ch_l >= lo_l && ch_l <= hi_l)
                            } else {
                                ch >= *lo && ch <= *hi
                            }
                        }
                        ClassItem::Digit => ch.is_ascii_digit(),
                        ClassItem::NotDigit => !ch.is_ascii_digit(),
                        ClassItem::Word => ch.is_alphanumeric() || ch == '_',
                        ClassItem::NotWord => !(ch.is_alphanumeric() || ch == '_'),
                        ClassItem::Space => ch.is_whitespace(),
                        ClassItem::NotSpace => !ch.is_whitespace(),
                    };
                    if hit {
                        matched = true;
                        break;
                    }
                }
                if *negated { !matched } else { matched }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum RegexAst {
    Empty,
    AnchorStart,
    AnchorEnd,
    Atom(CharMatcher),
    Concat(Vec<RegexAst>),
    Alt(Vec<RegexAst>),
    Repeat {
        inner: Box<RegexAst>,
        min: usize,
        max: Option<usize>,
    },
}

#[derive(Debug, Clone)]
enum NfaState {
    Match,
    Jump(usize),
    Split(usize, usize),
    Char(CharMatcher, usize),
    AnchorStart(usize),
    AnchorEnd(usize),
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
    depth: usize,
    case_insensitive: bool,
}

impl<'a> RegexParser<'a> {
    const MAX_GROUP_DEPTH: usize = 32;
    const MAX_REPEAT_BOUND: usize = 256;

    fn new(chars: &'a [char]) -> Self {
        Self {
            chars,
            pos: 0,
            depth: 0,
            case_insensitive: false,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_all(&mut self) -> Result<RegexAst, RegexError> {
        // Support leading `(?i)` inline case-insensitive directive
        if self.chars.get(self.pos..self.pos + 4) == Some(&['(', '?', 'i', ')']) {
            self.case_insensitive = true;
            self.pos += 4;
        }
        let ast = self.parse_alt()?;
        if self.pos < self.chars.len() {
            return Err(RegexError {
                message: format!("unexpected character '{}'", self.chars[self.pos]),
                position: self.pos,
            });
        }
        Ok(ast)
    }

    fn parse_alt(&mut self) -> Result<RegexAst, RegexError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.remove(0))
        } else {
            Ok(RegexAst::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<RegexAst, RegexError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            let quantified = self.parse_quantifiers(atom)?;
            items.push(quantified);
        }
        match items.len() {
            0 => Ok(RegexAst::Empty),
            1 => Ok(items.remove(0)),
            _ => Ok(RegexAst::Concat(items)),
        }
    }

    fn parse_atom(&mut self) -> Result<RegexAst, RegexError> {
        let pos = self.pos;
        let ch = self.peek().ok_or_else(|| RegexError {
            message: "unexpected end of pattern".to_string(),
            position: pos,
        })?;

        match ch {
            '^' => {
                self.pos += 1;
                Ok(RegexAst::AnchorStart)
            }
            '$' => {
                self.pos += 1;
                Ok(RegexAst::AnchorEnd)
            }
            '.' => {
                self.pos += 1;
                Ok(RegexAst::Atom(CharMatcher::Any))
            }
            '(' => {
                self.pos += 1;
                self.depth += 1;
                if self.depth > Self::MAX_GROUP_DEPTH {
                    return Err(RegexError {
                        message: "regex group nesting limit exceeded".to_string(),
                        position: pos,
                    });
                }
                // Optional non-capturing `(?:...)` or inline `(?i)`
                if self.chars.get(self.pos..self.pos + 2) == Some(&['?', ':']) {
                    self.pos += 2;
                } else if self.chars.get(self.pos..self.pos + 3) == Some(&['?', 'i', ':']) {
                    self.case_insensitive = true;
                    self.pos += 3;
                }
                let inner = self.parse_alt()?;
                if self.peek() != Some(')') {
                    return Err(RegexError {
                        message: "unclosed '(' group".to_string(),
                        position: pos,
                    });
                }
                self.pos += 1;
                self.depth -= 1;
                Ok(inner)
            }
            '[' => self.parse_char_class(),
            '\\' => {
                self.pos += 1;
                let matcher = self.parse_escape(pos)?;
                Ok(RegexAst::Atom(matcher))
            }
            '*' | '+' | '?' => Err(RegexError {
                message: format!("dangling quantifier '{ch}'"),
                position: pos,
            }),
            _ => {
                self.pos += 1;
                Ok(RegexAst::Atom(CharMatcher::Literal(ch)))
            }
        }
    }

    fn parse_escape(&mut self, esc_pos: usize) -> Result<CharMatcher, RegexError> {
        let next = self.peek().ok_or_else(|| RegexError {
            message: "trailing backslash".to_string(),
            position: esc_pos,
        })?;
        self.pos += 1;
        Ok(match next {
            'd' => CharMatcher::Digit,
            'D' => CharMatcher::NotDigit,
            'w' => CharMatcher::Word,
            'W' => CharMatcher::NotWord,
            's' => CharMatcher::Space,
            'S' => CharMatcher::NotSpace,
            't' => CharMatcher::Literal('\t'),
            'n' => CharMatcher::Literal('\n'),
            'r' => CharMatcher::Literal('\r'),
            other => CharMatcher::Literal(other),
        })
    }

    fn parse_char_class(&mut self) -> Result<RegexAst, RegexError> {
        let start_pos = self.pos;
        self.pos += 1; // skip '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };

        let mut items = Vec::new();
        let mut first = true;
        while let Some(c) = self.peek() {
            if c == ']' && !first {
                self.pos += 1;
                return Ok(RegexAst::Atom(CharMatcher::Class { negated, items }));
            }
            first = false;
            let item = self.parse_class_atom()?;
            // Check for range `a-z`
            if let ClassItem::Single(lo) = item
                && self.peek() == Some('-')
                && self.chars.get(self.pos + 1).is_some_and(|&nc| nc != ']')
            {
                self.pos += 1; // consume '-'
                let hi_item = self.parse_class_atom()?;
                if let ClassItem::Single(hi) = hi_item {
                    if lo > hi {
                        return Err(RegexError {
                            message: format!("invalid character range '{lo}-{hi}'"),
                            position: self.pos,
                        });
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

        Err(RegexError {
            message: "unclosed '[' character class".to_string(),
            position: start_pos,
        })
    }

    fn parse_class_atom(&mut self) -> Result<ClassItem, RegexError> {
        let pos = self.pos;
        let ch = self.peek().ok_or_else(|| RegexError {
            message: "unclosed character class".to_string(),
            position: pos,
        })?;
        self.pos += 1;
        if ch == '\\' {
            let esc = self.peek().ok_or_else(|| RegexError {
                message: "trailing backslash in character class".to_string(),
                position: pos,
            })?;
            self.pos += 1;
            Ok(match esc {
                'd' => ClassItem::Digit,
                'D' => ClassItem::NotDigit,
                'w' => ClassItem::Word,
                'W' => ClassItem::NotWord,
                's' => ClassItem::Space,
                'S' => ClassItem::NotSpace,
                't' => ClassItem::Single('\t'),
                'n' => ClassItem::Single('\n'),
                'r' => ClassItem::Single('\r'),
                other => ClassItem::Single(other),
            })
        } else {
            Ok(ClassItem::Single(ch))
        }
    }

    fn parse_quantifiers(&mut self, mut node: RegexAst) -> Result<RegexAst, RegexError> {
        while let Some(c) = self.peek() {
            match c {
                '*' => {
                    self.pos += 1;
                    if self.peek() == Some('?') {
                        self.pos += 1;
                    }
                    node = RegexAst::Repeat {
                        inner: Box::new(node),
                        min: 0,
                        max: None,
                    };
                }
                '+' => {
                    self.pos += 1;
                    if self.peek() == Some('?') {
                        self.pos += 1;
                    }
                    node = RegexAst::Repeat {
                        inner: Box::new(node),
                        min: 1,
                        max: None,
                    };
                }
                '?' => {
                    self.pos += 1;
                    if self.peek() == Some('?') {
                        self.pos += 1;
                    }
                    node = RegexAst::Repeat {
                        inner: Box::new(node),
                        min: 0,
                        max: Some(1),
                    };
                }
                '{' => {
                    if let Some((min, max)) = self.try_parse_brace_quantifier()? {
                        if self.peek() == Some('?') {
                            self.pos += 1;
                        }
                        node = RegexAst::Repeat {
                            inner: Box::new(node),
                            min,
                            max,
                        };
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        Ok(node)
    }

    fn try_parse_brace_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, RegexError> {
        let saved = self.pos;
        self.pos += 1; // skip '{'
        let min_start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == min_start {
            self.pos = saved;
            return Ok(None);
        }
        let min_str: String = self.chars[min_start..self.pos].iter().collect();
        let min: usize = min_str.parse().map_err(|_| RegexError {
            message: "repeat count overflow".to_string(),
            position: saved,
        })?;
        if min > Self::MAX_REPEAT_BOUND {
            return Err(RegexError {
                message: format!("repeat min {min} exceeds limit {}", Self::MAX_REPEAT_BOUND),
                position: saved,
            });
        }

        match self.peek() {
            Some('}') => {
                self.pos += 1;
                Ok(Some((min, Some(min))))
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    return Ok(Some((min, None)));
                }
                let max_start = self.pos;
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
                if self.pos == max_start || self.peek() != Some('}') {
                    self.pos = saved;
                    return Ok(None);
                }
                let max_str: String = self.chars[max_start..self.pos].iter().collect();
                let max: usize = max_str.parse().map_err(|_| RegexError {
                    message: "repeat max overflow".to_string(),
                    position: saved,
                })?;
                if max > Self::MAX_REPEAT_BOUND {
                    return Err(RegexError {
                        message: format!(
                            "repeat max {max} exceeds limit {}",
                            Self::MAX_REPEAT_BOUND
                        ),
                        position: saved,
                    });
                }
                if max < min {
                    return Err(RegexError {
                        message: format!("invalid repeat range {{{min},{max}}}"),
                        position: saved,
                    });
                }
                self.pos += 1; // skip '}'
                Ok(Some((min, Some(max))))
            }
            _ => {
                self.pos = saved;
                Ok(None)
            }
        }
    }
}

struct NfaCompiler {
    states: Vec<NfaState>,
}

impl NfaCompiler {
    const MAX_STATES: usize = 4096;

    fn new() -> Self {
        Self { states: Vec::new() }
    }

    fn push(&mut self, state: NfaState) -> Result<usize, RegexError> {
        if self.states.len() >= Self::MAX_STATES {
            return Err(RegexError {
                message: format!("NFA state limit ({}) exceeded", Self::MAX_STATES),
                position: 0,
            });
        }
        let id = self.states.len();
        self.states.push(state);
        Ok(id)
    }

    /// Compiles `ast` into a fragment `(start, end)` where `end` is a placeholder `Jump(0)`
    /// that the caller patches to the continuation state.
    fn compile_node(&mut self, ast: &RegexAst) -> Result<(usize, usize), RegexError> {
        match ast {
            RegexAst::Empty => {
                let s = self.push(NfaState::Jump(0))?;
                Ok((s, s))
            }
            RegexAst::AnchorStart => {
                let end = self.push(NfaState::Jump(0))?;
                let s = self.push(NfaState::AnchorStart(end))?;
                Ok((s, end))
            }
            RegexAst::AnchorEnd => {
                let end = self.push(NfaState::Jump(0))?;
                let s = self.push(NfaState::AnchorEnd(end))?;
                Ok((s, end))
            }
            RegexAst::Atom(matcher) => {
                let end = self.push(NfaState::Jump(0))?;
                let s = self.push(NfaState::Char(matcher.clone(), end))?;
                Ok((s, end))
            }
            RegexAst::Concat(items) => {
                if items.is_empty() {
                    return self.compile_node(&RegexAst::Empty);
                }
                let (first_start, mut prev_end) = self.compile_node(&items[0])?;
                for item in &items[1..] {
                    let (s, e) = self.compile_node(item)?;
                    self.states[prev_end] = NfaState::Jump(s);
                    prev_end = e;
                }
                Ok((first_start, prev_end))
            }
            RegexAst::Alt(branches) => {
                if branches.is_empty() {
                    return self.compile_node(&RegexAst::Empty);
                }
                let join = self.push(NfaState::Jump(0))?;
                let mut compiled = Vec::with_capacity(branches.len());
                for b in branches {
                    let (s, e) = self.compile_node(b)?;
                    self.states[e] = NfaState::Jump(join);
                    compiled.push(s);
                }
                let mut root = compiled[0];
                for &branch_start in &compiled[1..] {
                    root = self.push(NfaState::Split(root, branch_start))?;
                }
                Ok((root, join))
            }
            RegexAst::Repeat { inner, min, max } => {
                // Build `min` mandatory copies
                let mut chain_start: Option<usize> = None;
                let mut prev_end: Option<usize> = None;

                for _ in 0..*min {
                    let (s, e) = self.compile_node(inner)?;
                    if let Some(pe) = prev_end {
                        self.states[pe] = NfaState::Jump(s);
                    } else {
                        chain_start = Some(s);
                    }
                    prev_end = Some(e);
                }

                match max {
                    None => {
                        // Zero-or-more loop after `min` copies
                        let (body_s, body_e) = self.compile_node(inner)?;
                        let exit = self.push(NfaState::Jump(0))?;
                        let split = self.push(NfaState::Split(body_s, exit))?;
                        self.states[body_e] = NfaState::Jump(split);
                        if let Some(pe) = prev_end {
                            self.states[pe] = NfaState::Jump(split);
                            Ok((chain_start.unwrap(), exit))
                        } else {
                            Ok((split, exit))
                        }
                    }
                    Some(max_val) => {
                        let extra = max_val.saturating_sub(*min);
                        for _ in 0..extra {
                            let (body_s, body_e) = self.compile_node(inner)?;
                            let opt_end = self.push(NfaState::Jump(0))?;
                            let split = self.push(NfaState::Split(body_s, opt_end))?;
                            self.states[body_e] = NfaState::Jump(opt_end);
                            if let Some(pe) = prev_end {
                                self.states[pe] = NfaState::Jump(split);
                            } else {
                                chain_start = Some(split);
                            }
                            prev_end = Some(opt_end);
                        }
                        if let (Some(cs), Some(pe)) = (chain_start, prev_end) {
                            Ok((cs, pe))
                        } else {
                            self.compile_node(&RegexAst::Empty)
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct AnchorSummary {
    /// If the node matches ONLY one exact fixed literal string, holds that string.
    exact: Option<String>,
    /// Required literal substrings (length >= 3 chars) that MUST appear in any match.
    required: Vec<String>,
}

fn extract_regex_anchors(ast: &RegexAst) -> AnchorSummary {
    match ast {
        RegexAst::Atom(CharMatcher::Literal(c)) => AnchorSummary {
            exact: Some(c.to_string()),
            required: Vec::new(),
        },
        RegexAst::Empty | RegexAst::AnchorStart | RegexAst::AnchorEnd | RegexAst::Atom(_) => {
            AnchorSummary::default()
        }
        RegexAst::Concat(items) => {
            let mut required = Vec::new();
            let mut run = String::new();
            let mut all_exact = true;
            for item in items {
                let sub = extract_regex_anchors(item);
                if let Some(ex) = sub.exact {
                    run.push_str(&ex);
                } else {
                    all_exact = false;
                    if run.chars().count() >= 3 {
                        required.push(std::mem::take(&mut run));
                    } else {
                        run.clear();
                    }
                    required.extend(sub.required);
                }
            }
            if all_exact {
                let exact_str = if run.is_empty() {
                    None
                } else {
                    Some(run.clone())
                };
                if run.chars().count() >= 3 {
                    required.push(run);
                }
                AnchorSummary {
                    exact: exact_str,
                    required,
                }
            } else {
                if run.chars().count() >= 3 {
                    required.push(run);
                }
                AnchorSummary {
                    exact: None,
                    required,
                }
            }
        }
        RegexAst::Alt(branches) => {
            if branches.is_empty() {
                return AnchorSummary::default();
            }
            let summaries: Vec<AnchorSummary> =
                branches.iter().map(extract_regex_anchors).collect();
            let mut first_set: Vec<String> = summaries[0]
                .required
                .iter()
                .map(|s| s.to_lowercase())
                .collect();
            if let Some(ex) = &summaries[0].exact
                && ex.chars().count() >= 3
            {
                first_set.push(ex.to_lowercase());
            }
            let common: Vec<String> = first_set
                .into_iter()
                .filter(|cand| {
                    summaries[1..].iter().all(|s| {
                        s.required.iter().any(|r| r.to_lowercase().contains(cand))
                            || s.exact
                                .as_ref()
                                .is_some_and(|e| e.to_lowercase().contains(cand))
                    })
                })
                .collect();
            AnchorSummary {
                exact: None,
                required: common,
            }
        }
        RegexAst::Repeat { inner, min, max } => {
            if *min == 0 {
                return AnchorSummary::default();
            }
            let sub = extract_regex_anchors(inner);
            let mut required = sub.required;
            let exact = if let Some(ex) = &sub.exact {
                if *max == Some(*min) && *min <= 16 {
                    let rep = ex.repeat(*min);
                    if rep.chars().count() >= 3 {
                        required.push(rep.clone());
                    }
                    Some(rep)
                } else {
                    let rep = ex.repeat((*min).min(8));
                    if rep.chars().count() >= 3 {
                        required.push(rep);
                    }
                    None
                }
            } else {
                None
            };
            AnchorSummary { exact, required }
        }
    }
}

/// Clean-room Thompson NFA bounded regular expression engine.
///
/// Guarantees `O(N * M)` linear execution time in text length `N` and state count `M`,
/// eliminating catastrophic exponential backtracking (ReDoS). Automatically extracts
/// required literal anchors (`>= 3` chars) to accelerate search via the trigram index.
#[derive(Debug, Clone)]
pub struct BoundedRegex {
    pattern: String,
    states: Vec<NfaState>,
    start: usize,
    case_insensitive: bool,
    required_literals: Vec<String>,
}

impl BoundedRegex {
    pub const MAX_PATTERN_CHARS: usize = 4096;

    /// Compiles `pattern` into a bounded Thompson NFA.
    pub fn compile(pattern: &str) -> Result<Self, RegexError> {
        let chars: Vec<char> = pattern.chars().collect();
        if chars.len() > Self::MAX_PATTERN_CHARS {
            return Err(RegexError {
                message: format!(
                    "regex pattern length {} exceeds limit {}",
                    chars.len(),
                    Self::MAX_PATTERN_CHARS
                ),
                position: 0,
            });
        }
        let mut parser = RegexParser::new(&chars);
        let ast = parser.parse_all()?;
        let case_insensitive = parser.case_insensitive;

        let anchor_summary = extract_regex_anchors(&ast);
        let mut seen = HashSet::new();
        let mut required_literals = Vec::new();
        for lit in anchor_summary
            .required
            .into_iter()
            .chain(anchor_summary.exact)
        {
            let lower = lit.to_lowercase();
            if lower.chars().count() >= 3 && seen.insert(lower.clone()) {
                required_literals.push(lower);
            }
        }

        let mut compiler = NfaCompiler::new();
        let (start, end) = compiler.compile_node(&ast)?;
        let match_id = compiler.push(NfaState::Match)?;
        compiler.states[end] = NfaState::Jump(match_id);

        Ok(Self {
            pattern: pattern.to_string(),
            states: compiler.states,
            start,
            case_insensitive,
            required_literals,
        })
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    pub fn state_count(&self) -> usize {
        self.states.len()
    }

    /// Lowercased required literal substrings (`>= 3` chars) guaranteed to appear in every match.
    pub fn required_literals(&self) -> &[String] {
        &self.required_literals
    }

    /// Returns `true` if the regex matches anywhere inside `text`, in guaranteed `O(N * M)` time.
    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let n_states = self.states.len();
        let mut visited_gen = vec![0u32; n_states];
        let mut gen_counter = 1u32;
        let mut current = Vec::with_capacity(n_states.min(64));
        let mut next = Vec::with_capacity(n_states.min(64));
        let mut stack = Vec::with_capacity(32);

        for pos in 0..=chars.len() {
            // Seed unanchored start at every char boundary
            self.add_state(
                self.start,
                pos,
                chars.len(),
                &mut current,
                &mut visited_gen,
                gen_counter,
                &mut stack,
            );
            for &sid in &current {
                if matches!(self.states[sid], NfaState::Match) {
                    return true;
                }
            }
            if pos == chars.len() {
                break;
            }
            let ch = chars[pos];
            gen_counter = gen_counter.wrapping_add(1).max(1);
            next.clear();
            for &sid in &current {
                if let NfaState::Char(ref matcher, target) = self.states[sid]
                    && matcher.matches(ch, self.case_insensitive)
                {
                    self.add_state(
                        target,
                        pos + 1,
                        chars.len(),
                        &mut next,
                        &mut visited_gen,
                        gen_counter,
                        &mut stack,
                    );
                }
            }
            std::mem::swap(&mut current, &mut next);
        }
        false
    }

    /// Finds the leftmost match span `(start_char, end_char)` in `text` in `O(N * M)` time.
    pub fn find(&self, text: &str) -> Option<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        let n_states = self.states.len();
        let mut cur_starts = vec![usize::MAX; n_states];
        let mut nxt_starts = vec![usize::MAX; n_states];
        let mut current = Vec::with_capacity(n_states.min(64));
        let mut next = Vec::with_capacity(n_states.min(64));
        let mut stack = Vec::with_capacity(32);
        let mut best: Option<(usize, usize)> = None;

        for pos in 0..=chars.len() {
            self.add_state_with_start(
                self.start,
                pos,
                pos,
                chars.len(),
                &mut current,
                &mut cur_starts,
                &mut stack,
            );

            for &sid in &current {
                if matches!(self.states[sid], NfaState::Match) {
                    let m_start = cur_starts[sid];
                    match best {
                        None => best = Some((m_start, pos)),
                        Some((bs, be)) => {
                            if m_start < bs || (m_start == bs && pos > be) {
                                best = Some((m_start, pos));
                            }
                        }
                    }
                }
            }

            if pos == chars.len() {
                break;
            }
            let ch = chars[pos];
            next.clear();
            for &sid in &current {
                let m_start = cur_starts[sid];
                if let NfaState::Char(ref matcher, target) = self.states[sid]
                    && matcher.matches(ch, self.case_insensitive)
                {
                    self.add_state_with_start(
                        target,
                        m_start,
                        pos + 1,
                        chars.len(),
                        &mut next,
                        &mut nxt_starts,
                        &mut stack,
                    );
                }
            }
            for &sid in &current {
                cur_starts[sid] = usize::MAX;
            }
            std::mem::swap(&mut current, &mut next);
            std::mem::swap(&mut cur_starts, &mut nxt_starts);
        }
        best
    }

    #[allow(clippy::too_many_arguments)]
    fn add_state(
        &self,
        start_id: usize,
        pos: usize,
        text_len: usize,
        out: &mut Vec<usize>,
        visited_gen: &mut [u32],
        gen_tag: u32,
        stack: &mut Vec<usize>,
    ) {
        stack.clear();
        stack.push(start_id);
        while let Some(sid) = stack.pop() {
            if visited_gen[sid] == gen_tag {
                continue;
            }
            visited_gen[sid] = gen_tag;
            match self.states[sid] {
                NfaState::Jump(t) => stack.push(t),
                NfaState::Split(a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                NfaState::AnchorStart(t) => {
                    if pos == 0 {
                        stack.push(t);
                    }
                }
                NfaState::AnchorEnd(t) => {
                    if pos == text_len {
                        stack.push(t);
                    }
                }
                NfaState::Char(_, _) | NfaState::Match => out.push(sid),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_state_with_start(
        &self,
        start_id: usize,
        match_start: usize,
        pos: usize,
        text_len: usize,
        out: &mut Vec<usize>,
        starts: &mut [usize],
        stack: &mut Vec<usize>,
    ) {
        stack.clear();
        stack.push(start_id);
        while let Some(sid) = stack.pop() {
            if starts[sid] <= match_start {
                continue;
            }
            let was_unseen = starts[sid] == usize::MAX;
            starts[sid] = match_start;
            match self.states[sid] {
                NfaState::Jump(t) => stack.push(t),
                NfaState::Split(a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                NfaState::AnchorStart(t) => {
                    if pos == 0 {
                        stack.push(t);
                    }
                }
                NfaState::AnchorEnd(t) => {
                    if pos == text_len {
                        stack.push(t);
                    }
                }
                NfaState::Char(_, _) | NfaState::Match => {
                    if was_unseen {
                        out.push(sid);
                    }
                }
            }
        }
    }
}

// ============================================================================
// 3. Style-Attribute Inverted Bitmap Index & Control Kind Filter
// ============================================================================

/// Inline control category indexed in [`StyleIndex`] and queried via [`QueryExpr::HasControl`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ControlKindFilter {
    Table,
    Equation,
    Picture,
    Shape,
    TextBox,
    Field,
    Footnote,
    Chart,
    Emf,
}

#[inline]
fn f64_eq_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0_f64.to_bits()
    } else if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

#[inline]
fn color_to_rgb_u32(c: ColorRef) -> u32 {
    (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)
}

#[inline]
fn alignment_key(a: Alignment) -> &'static str {
    match a {
        Alignment::Justify => "Justify",
        Alignment::Left => "Left",
        Alignment::Right => "Right",
        Alignment::Center => "Center",
        Alignment::Distribute => "Distribute",
        Alignment::DistributeSpace => "DistributeSpace",
    }
}

#[inline]
fn pt_to_tenths(pt: f64) -> u32 {
    (pt.max(0.0) * 10.0).round() as u32
}

/// Multi-attribute style filter evaluated via `O(N/64)` bitwise intersections against [`StyleIndex`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StyleFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strikeout: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size_range_pt: Option<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<ColorRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment: Option<Alignment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading_level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_table: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_footnote: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_equation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_picture: Option<bool>,
}

impl PartialEq for StyleFilter {
    fn eq(&self, other: &Self) -> bool {
        let range_eq = match (self.font_size_range_pt, other.font_size_range_pt) {
            (None, None) => true,
            (Some((a1, a2)), Some((b1, b2))) => {
                f64_eq_bits(a1) == f64_eq_bits(b1) && f64_eq_bits(a2) == f64_eq_bits(b2)
            }
            _ => false,
        };
        self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.strikeout == other.strikeout
            && self.font_name == other.font_name
            && range_eq
            && self.text_color == other.text_color
            && self.alignment == other.alignment
            && self.heading_level == other.heading_level
            && self.style_id == other.style_id
            && self.in_table == other.in_table
            && self.has_footnote == other.has_footnote
            && self.has_equation == other.has_equation
            && self.has_picture == other.has_picture
    }
}

impl Eq for StyleFilter {}

impl StyleFilter {
    pub fn is_empty(&self) -> bool {
        self.bold.is_none()
            && self.italic.is_none()
            && self.underline.is_none()
            && self.strikeout.is_none()
            && self.font_name.is_none()
            && self.font_size_range_pt.is_none()
            && self.text_color.is_none()
            && self.alignment.is_none()
            && self.heading_level.is_none()
            && self.style_id.is_none()
            && self.in_table.is_none()
            && self.has_footnote.is_none()
            && self.has_equation.is_none()
            && self.has_picture.is_none()
    }

    pub fn is_contradictory(&self) -> bool {
        if let Some((min_pt, max_pt)) = self.font_size_range_pt
            && (min_pt.is_nan() || max_pt.is_nan() || min_pt > max_pt)
        {
            return true;
        }
        false
    }

    /// Returns `true` if two `StyleFilter`s have directly conflicting boolean or scalar requirements.
    pub fn conflicts_with(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.bold, other.bold)
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (self.italic, other.italic)
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (self.underline, other.underline)
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (self.strikeout, other.strikeout)
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (self.in_table, other.in_table)
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (self.has_footnote, other.has_footnote)
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (self.has_equation, other.has_equation)
            && a != b
        {
            return true;
        }
        if let (Some(a), Some(b)) = (self.has_picture, other.has_picture)
            && a != b
        {
            return true;
        }
        if let (Some((a_min, a_max)), Some((b_min, b_max))) =
            (self.font_size_range_pt, other.font_size_range_pt)
            && a_min.max(b_min) > a_max.min(b_max)
        {
            return true;
        }
        false
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(v) = self.bold {
            parts.push(format!("bold={v}"));
        }
        if let Some(v) = self.italic {
            parts.push(format!("italic={v}"));
        }
        if let Some(v) = self.underline {
            parts.push(format!("underline={v}"));
        }
        if let Some(v) = self.strikeout {
            parts.push(format!("strikeout={v}"));
        }
        if let Some(ref f) = self.font_name {
            parts.push(format!("font={f:?}"));
        }
        if let Some((lo, hi)) = self.font_size_range_pt {
            parts.push(format!("size={lo:.1}..={hi:.1}pt"));
        }
        if let Some(c) = self.text_color {
            parts.push(format!("color=#{:02X}{:02X}{:02X}", c.r, c.g, c.b));
        }
        if let Some(a) = self.alignment {
            parts.push(format!("align={}", alignment_key(a)));
        }
        if let Some(h) = self.heading_level {
            parts.push(format!("heading={h}"));
        }
        if let Some(s) = self.style_id {
            parts.push(format!("style_id={s}"));
        }
        if let Some(v) = self.in_table {
            parts.push(format!("in_table={v}"));
        }
        if let Some(v) = self.has_footnote {
            parts.push(format!("has_footnote={v}"));
        }
        if let Some(v) = self.has_equation {
            parts.push(format!("has_equation={v}"));
        }
        if let Some(v) = self.has_picture {
            parts.push(format!("has_picture={v}"));
        }
        if parts.is_empty() {
            "*".to_string()
        } else {
            parts.join(",")
        }
    }
}

/// Denormalized style metadata stored per [`IndexedEntry`] for residual filtering & linear-scan oracle.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EntryStyleMeta {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub font_names: Vec<String>,
    pub font_sizes_tenths_pt: Vec<u32>,
    pub text_colors: Vec<u32>,
    pub alignments: Vec<Alignment>,
    pub heading_levels: Vec<u8>,
    pub style_ids: Vec<u16>,
}

/// Pre-indexed style-attribute inverted bitmap index (`O(N/64)` bitwise intersections).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StyleIndex {
    pub bold: BitSet,
    pub italic: BitSet,
    pub underline: BitSet,
    pub strikeout: BitSet,
    pub by_font_name: HashMap<String, BitSet>,
    pub by_font_size_tenths_pt: BTreeMap<u32, BitSet>,
    pub by_text_color: HashMap<u32, BitSet>,
    pub by_alignment: HashMap<String, BitSet>,
    pub by_heading_level: BTreeMap<u8, BitSet>,
    pub by_style_id: HashMap<u16, BitSet>,
    pub has_footnote: BitSet,
    pub has_picture: BitSet,
    pub by_control: HashMap<ControlKindFilter, BitSet>,
}

impl StyleIndex {
    fn with_len(total: usize) -> Self {
        Self {
            bold: BitSet::with_len(total),
            italic: BitSet::with_len(total),
            underline: BitSet::with_len(total),
            strikeout: BitSet::with_len(total),
            by_font_name: HashMap::new(),
            by_font_size_tenths_pt: BTreeMap::new(),
            by_text_color: HashMap::new(),
            by_alignment: HashMap::new(),
            by_heading_level: BTreeMap::new(),
            by_style_id: HashMap::new(),
            has_footnote: BitSet::with_len(total),
            has_picture: BitSet::with_len(total),
            by_control: HashMap::new(),
        }
    }

    /// Evaluates a [`StyleFilter`] into an exact matching [`BitSet`] using word-aligned `u64` ops.
    pub fn eval_filter(
        &self,
        filter: &StyleFilter,
        total_entries: usize,
        in_table_bs: &BitSet,
        has_equation_bs: &BitSet,
    ) -> BitSet {
        if total_entries == 0 || filter.is_contradictory() {
            return BitSet::with_len(total_entries);
        }
        let mut acc = BitSet::all_ones(total_entries);

        let apply_bool = |acc: &mut BitSet, want: Option<bool>, mask: &BitSet| {
            if let Some(flag) = want {
                if flag {
                    acc.and_inplace(mask);
                } else {
                    acc.andnot_inplace(mask);
                }
            }
        };

        apply_bool(&mut acc, filter.bold, &self.bold);
        apply_bool(&mut acc, filter.italic, &self.italic);
        apply_bool(&mut acc, filter.underline, &self.underline);
        apply_bool(&mut acc, filter.strikeout, &self.strikeout);
        apply_bool(&mut acc, filter.in_table, in_table_bs);
        apply_bool(&mut acc, filter.has_footnote, &self.has_footnote);
        apply_bool(&mut acc, filter.has_equation, has_equation_bs);
        apply_bool(&mut acc, filter.has_picture, &self.has_picture);

        if acc.is_all_zero() {
            return acc;
        }

        if let Some(ref font) = filter.font_name {
            let needle = font.trim().to_lowercase();
            if needle.is_empty() {
                return BitSet::with_len(total_entries);
            }
            if let Some(exact_bs) = self.by_font_name.get(&needle) {
                acc.and_inplace(exact_bs);
            } else {
                // Support case-insensitive substring font match (e.g., "돋움" matches "함초롬돋움")
                let mut font_union = BitSet::with_len(total_entries);
                for (fname, bs) in &self.by_font_name {
                    if fname.contains(&needle) {
                        font_union.or_inplace(bs);
                    }
                }
                acc.and_inplace(&font_union);
            }
        }

        if acc.is_all_zero() {
            return acc;
        }

        if let Some((min_pt, max_pt)) = filter.font_size_range_pt {
            let lo = pt_to_tenths(min_pt);
            let hi = pt_to_tenths(max_pt);
            let mut size_union = BitSet::with_len(total_entries);
            for (_, bs) in self.by_font_size_tenths_pt.range(lo..=hi) {
                size_union.or_inplace(bs);
            }
            acc.and_inplace(&size_union);
        }

        if acc.is_all_zero() {
            return acc;
        }

        if let Some(color) = filter.text_color {
            let rgb = color_to_rgb_u32(color);
            if let Some(bs) = self.by_text_color.get(&rgb) {
                acc.and_inplace(bs);
            } else {
                return BitSet::with_len(total_entries);
            }
        }

        if let Some(align) = filter.alignment {
            if let Some(bs) = self.by_alignment.get(alignment_key(align)) {
                acc.and_inplace(bs);
            } else {
                return BitSet::with_len(total_entries);
            }
        }

        if let Some(lvl) = filter.heading_level {
            if let Some(bs) = self.by_heading_level.get(&lvl) {
                acc.and_inplace(bs);
            } else {
                return BitSet::with_len(total_entries);
            }
        }

        if let Some(sid) = filter.style_id {
            if let Some(bs) = self.by_style_id.get(&sid) {
                acc.and_inplace(bs);
            } else {
                return BitSet::with_len(total_entries);
            }
        }

        acc
    }
}

// ============================================================================
// 4. Lightweight 2D Grid Spatial Index (from paint::TextSourceTable)
// ============================================================================

/// Visual bounding box entry in [`SpatialIndex`], linking rendered page geometry back to logical IR.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpatialBox {
    pub page: usize,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub section: usize,
    pub paragraph: usize,
    pub char_offset: usize,
    pub char_len: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<TextSourceId>,
}

impl SpatialBox {
    /// Returns `true` when this box intersects the axis-aligned rectangle `(qx, qy, qw, qh)`.
    #[inline]
    pub fn intersects(&self, qx: f64, qy: f64, qw: f64, qh: f64) -> bool {
        if !qx.is_finite() || !qy.is_finite() || !qw.is_finite() || !qh.is_finite() {
            return false;
        }
        if qw < 0.0 || qh < 0.0 {
            return false;
        }
        let x2 = self.x + self.w;
        let y2 = self.y + self.h;
        let qx2 = qx + qw;
        let qy2 = qy + qh;
        self.x <= qx2 && x2 >= qx && self.y <= qy2 && y2 >= qy
    }
}

/// Page-partitioned 2D uniform-grid spatial index built from [`TextSourceTable`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpatialIndex {
    cell_size: f64,
    boxes: Vec<SpatialBox>,
    /// Per-page uniform grid: `(page, grid_x, grid_y) -> Vec<box_idx>`.
    #[serde(skip)]
    grid: HashMap<(usize, i32, i32), Vec<usize>>,
    /// Per-page list of box indices.
    #[serde(skip)]
    by_page: BTreeMap<usize, Vec<usize>>,
    /// Per-page bitset of resolved `DocumentIndex` entry IDs.
    #[serde(skip)]
    page_entry_bitsets: BTreeMap<usize, BitSet>,
    #[serde(default)]
    total_doc_entries: usize,
}

impl Default for SpatialIndex {
    fn default() -> Self {
        Self::new(64.0)
    }
}

impl SpatialIndex {
    pub const DEFAULT_CELL_SIZE: f64 = 64.0;

    pub fn new(cell_size: f64) -> Self {
        Self {
            cell_size: cell_size.max(4.0),
            boxes: Vec::new(),
            grid: HashMap::new(),
            by_page: BTreeMap::new(),
            page_entry_bitsets: BTreeMap::new(),
            total_doc_entries: 0,
        }
    }

    /// Builds a [`SpatialIndex`] directly from a [`TextSourceTable`] and optional [`DocumentIndex`].
    pub fn from_text_source_table(
        table: &TextSourceTable,
        doc_index: Option<&DocumentIndex>,
    ) -> Self {
        let mut idx = Self::new(Self::DEFAULT_CELL_SIZE);
        let mut para_lookup: HashMap<(usize, usize), u32> = HashMap::new();
        if let Some(didx) = doc_index {
            idx.total_doc_entries = didx.entries.len();
            for entry in &didx.entries {
                if entry.table_cell.is_none() {
                    para_lookup.insert((entry.section, entry.paragraph), entry.id);
                }
            }
        }
        for vgb in table.entries() {
            if !vgb.is_finite() {
                continue;
            }
            let entry_id = para_lookup
                .get(&(vgb.logical_start.section_idx, vgb.logical_start.para_idx))
                .copied();
            idx.insert_box(SpatialBox {
                page: vgb.page_idx,
                x: vgb.x,
                y: vgb.y,
                w: vgb.width,
                h: vgb.height,
                section: vgb.logical_start.section_idx,
                paragraph: vgb.logical_start.para_idx,
                char_offset: vgb.logical_start.char_offset,
                char_len: vgb.char_len,
                entry_id,
                source_id: Some(vgb.id),
            });
        }
        idx
    }

    /// Inserts a [`SpatialBox`] into the 2D uniform grid and per-page catalogs.
    pub fn insert_box(&mut self, sbox: SpatialBox) {
        let box_idx = self.boxes.len();
        let page = sbox.page;
        let gx0 = (sbox.x / self.cell_size).floor() as i32;
        let gy0 = (sbox.y / self.cell_size).floor() as i32;
        let gx1 = ((sbox.x + sbox.w) / self.cell_size).floor() as i32;
        let gy1 = ((sbox.y + sbox.h) / self.cell_size).floor() as i32;
        let entry_id = sbox.entry_id;

        self.boxes.push(sbox);
        self.by_page.entry(page).or_default().push(box_idx);

        // Cap span per box to avoid huge grid explosions on degenerate infinite coordinates
        let max_gx = gx1.min(gx0.saturating_add(128));
        let max_gy = gy1.min(gy0.saturating_add(128));
        for gx in gx0..=max_gx {
            for gy in gy0..=max_gy {
                self.grid.entry((page, gx, gy)).or_default().push(box_idx);
            }
        }
        if let Some(eid) = entry_id {
            let bs = self
                .page_entry_bitsets
                .entry(page)
                .or_insert_with(|| BitSet::with_len(self.total_doc_entries.max(eid as usize + 1)));
            bs.set(eid as usize);
        }
    }

    /// Rebuilds transient grid maps after deserialization.
    pub fn rebuild_grid(&mut self) {
        self.grid.clear();
        self.by_page.clear();
        self.page_entry_bitsets.clear();
        let cell_size = self.cell_size.max(4.0);
        for (box_idx, sbox) in self.boxes.iter().enumerate() {
            self.by_page.entry(sbox.page).or_default().push(box_idx);
            let gx0 = (sbox.x / cell_size).floor() as i32;
            let gy0 = (sbox.y / cell_size).floor() as i32;
            let gx1 = ((sbox.x + sbox.w) / cell_size).floor() as i32;
            let gy1 = ((sbox.y + sbox.h) / cell_size).floor() as i32;
            let max_gx = gx1.min(gx0.saturating_add(128));
            let max_gy = gy1.min(gy0.saturating_add(128));
            for gx in gx0..=max_gx {
                for gy in gy0..=max_gy {
                    self.grid
                        .entry((sbox.page, gx, gy))
                        .or_default()
                        .push(box_idx);
                }
            }
            if let Some(eid) = sbox.entry_id {
                let bs = self.page_entry_bitsets.entry(sbox.page).or_insert_with(|| {
                    BitSet::with_len(self.total_doc_entries.max(eid as usize + 1))
                });
                bs.set(eid as usize);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.boxes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    pub fn boxes(&self) -> &[SpatialBox] {
        &self.boxes
    }

    /// Queries all [`SpatialBox`]es on `page` intersecting rectangle `(x, y, w, h)`.
    pub fn query_rect(&self, page: usize, x: f64, y: f64, w: f64, h: f64) -> Vec<&SpatialBox> {
        if !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
            || w < 0.0
            || h < 0.0
        {
            return Vec::new();
        }
        let gx0 = (x / self.cell_size).floor() as i32;
        let gy0 = (y / self.cell_size).floor() as i32;
        let gx1 = ((x + w) / self.cell_size).floor() as i32;
        let gy1 = ((y + h) / self.cell_size).floor() as i32;

        let mut seen = HashSet::new();
        let mut results = Vec::new();
        let max_gx = gx1.min(gx0.saturating_add(256));
        let max_gy = gy1.min(gy0.saturating_add(256));

        for gx in gx0..=max_gx {
            for gy in gy0..=max_gy {
                if let Some(bucket) = self.grid.get(&(page, gx, gy)) {
                    for &bidx in bucket {
                        if seen.insert(bidx) {
                            let sbox = &self.boxes[bidx];
                            if sbox.intersects(x, y, w, h) {
                                results.push(sbox);
                            }
                        }
                    }
                }
            }
        }
        results.sort_by_key(|b| (b.section, b.paragraph, b.char_offset));
        results
    }

    /// Queries strictly ascending deduplicated [`DocumentIndex`] entry IDs intersecting `(page, x, y, w, h)`.
    pub fn query_entry_ids(&self, page: usize, x: f64, y: f64, w: f64, h: f64) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .query_rect(page, x, y, w, h)
            .into_iter()
            .filter_map(|b| b.entry_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Returns the bitset of entry IDs appearing on `page`, if any.
    pub fn page_bitset(&self, page: usize) -> Option<&BitSet> {
        self.page_entry_bitsets.get(&page)
    }

    /// Returns strictly ascending deduplicated [`DocumentIndex`] entry IDs appearing on `page`.
    pub fn entry_ids_on_page(&self, page: usize) -> Vec<u32> {
        if let Some(bs) = self.page_entry_bitsets.get(&page) {
            return bs.to_sorted_ids();
        }
        let Some(indices) = self.by_page.get(&page) else {
            return Vec::new();
        };
        let mut ids: Vec<u32> = indices
            .iter()
            .filter_map(|&i| self.boxes[i].entry_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

// ============================================================================
// 5. DocumentIndex & Indexing Pipeline
// ============================================================================

/// Indexed occurrence of a document field (`ClickHere`, `Hyperlink`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldIndexEntry {
    pub entry_id: u32,
    pub value: String,
    pub location: String,
}

/// Flattened searchable unit (either a top-level paragraph or an individual table cell).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexedEntry {
    pub id: u32,
    pub section: usize,
    pub paragraph: usize,
    pub table_cell: Option<(usize, usize, usize)>,
    pub location: String,
    pub text: String,
    pub text_lower: String,
    pub in_table: bool,
    pub has_table: bool,
    pub has_equation: bool,
    pub fields: Vec<(String, String)>,
    #[serde(default)]
    pub has_footnote: bool,
    #[serde(default)]
    pub has_picture: bool,
    #[serde(default)]
    pub style: EntryStyleMeta,
    #[serde(default)]
    pub controls: Vec<ControlKindFilter>,
}

/// Revision-tracked inverted, trigram-bitset, positional, style-bitmap, and spatial index
/// for a [`Document`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentIndex {
    pub revision: u64,
    pub entries: Vec<IndexedEntry>,
    /// Trigram -> sorted ascending posting IDs.
    pub trigrams: HashMap<String, Vec<u32>>,
    /// Trigram -> word-aligned `BitSet` posting lists for O(N/64) pre-filtering.
    #[serde(default)]
    pub trigram_bitsets: HashMap<String, BitSet>,
    /// Normalized lowercase token -> sorted ascending posting IDs.
    pub tokens: HashMap<String, Vec<u32>>,
    /// Normalized lowercase token -> sorted `(entry_id, sorted_token_positions)` for phrase & proximity queries.
    #[serde(default)]
    pub token_positions: HashMap<String, Vec<(u32, Vec<u32>)>>,
    /// Field name -> occurrences (value + entry ID + location).
    pub fields: HashMap<String, Vec<FieldIndexEntry>>,
    /// Bitset & sorted IDs for entries containing or belonging to a table.
    pub has_table: BitSet,
    pub has_table_ids: Vec<u32>,
    /// Bitset & sorted IDs for entries located inside a table cell.
    pub in_table: BitSet,
    pub in_table_ids: Vec<u32>,
    /// Bitset & sorted IDs for entries containing an equation control.
    pub has_equation: BitSet,
    pub has_equation_ids: Vec<u32>,
    /// Half-open posting ID range `[start, end)` per document section.
    pub section_ranges: Vec<(u32, u32)>,
    /// Token count per indexed entry (for Okapi BM25 length normalization).
    #[serde(default)]
    pub entry_doc_lens: Vec<u32>,
    /// Mean token count across all indexed entries (minimum 1.0).
    #[serde(default)]
    pub avg_doc_len: f64,
    /// Pre-indexed style-attribute & inline-control inverted bitmap index.
    #[serde(default)]
    pub style_index: StyleIndex,
    /// Optional 2D page-partitioned spatial index built from `paint::TextSourceTable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial: Option<SpatialIndex>,
}

impl DocumentIndex {
    /// Builds a complete inverted, positional, trigram-bitset, and style-bitmap index
    /// for `doc` at `revision`.
    pub fn build(doc: &Document, revision: u64) -> Self {
        let mut entries: Vec<IndexedEntry> = Vec::new();
        let mut trigrams: HashMap<String, Vec<u32>> = HashMap::new();
        let mut tokens: HashMap<String, Vec<u32>> = HashMap::new();
        let mut token_positions: HashMap<String, Vec<(u32, Vec<u32>)>> = HashMap::new();
        let mut fields: HashMap<String, Vec<FieldIndexEntry>> = HashMap::new();
        let mut has_table_ids: Vec<u32> = Vec::new();
        let mut in_table_ids: Vec<u32> = Vec::new();
        let mut has_equation_ids: Vec<u32> = Vec::new();
        let mut section_ranges: Vec<(u32, u32)> = Vec::with_capacity(doc.sections.len());
        let mut entry_doc_lens: Vec<u32> = Vec::new();
        let mut total_tokens: u64 = 0;

        for (s_idx, sec) in doc.sections.iter().enumerate() {
            let start_id = entries.len() as u32;
            for (p_idx, p) in sec.paragraphs.iter().enumerate() {
                let para_id = entries.len() as u32;
                let text = p.plain_text();
                let text_lower = text.to_lowercase();
                let location = format!("s{s_idx}:pi={p_idx}");
                let has_tbl = p.tables().next().is_some();
                let has_eq = para_has_direct_equation(p);
                let mut para_fields = Vec::new();
                collect_direct_fields(p, &mut para_fields);
                let (style, controls, has_fn, has_pic) = extract_para_style_and_controls(doc, p);

                let tok_len = index_entry_postings(
                    para_id,
                    &text_lower,
                    &location,
                    &para_fields,
                    &mut trigrams,
                    &mut tokens,
                    &mut token_positions,
                    &mut fields,
                );
                entry_doc_lens.push(tok_len);
                total_tokens += u64::from(tok_len);

                if has_tbl {
                    has_table_ids.push(para_id);
                }
                if has_eq {
                    has_equation_ids.push(para_id);
                }

                entries.push(IndexedEntry {
                    id: para_id,
                    section: s_idx,
                    paragraph: p_idx,
                    table_cell: None,
                    location,
                    text,
                    text_lower,
                    in_table: false,
                    has_table: has_tbl,
                    has_equation: has_eq,
                    fields: para_fields,
                    has_footnote: has_fn,
                    has_picture: has_pic,
                    style,
                    controls,
                });

                for (t_idx, tbl) in p.tables().enumerate() {
                    for (r_idx, row) in tbl.rows.iter().enumerate() {
                        for (c_idx, cell) in row.cells.iter().enumerate() {
                            let cell_id = entries.len() as u32;
                            let ctext = cell.plain_text();
                            let ctext_lower = ctext.to_lowercase();
                            let cloc = format!("s{s_idx}:pi={p_idx}:tbl={t_idx}:r{r_idx}c{c_idx}");
                            let cell_has_eq = cell.paragraphs.iter().any(para_has_direct_equation);
                            let mut cell_fields = Vec::new();
                            for cp in &cell.paragraphs {
                                collect_direct_fields(cp, &mut cell_fields);
                            }
                            let (cstyle, ccontrols, c_fn, c_pic) =
                                extract_paragraphs_style_and_controls(doc, &cell.paragraphs);

                            let ctok_len = index_entry_postings(
                                cell_id,
                                &ctext_lower,
                                &cloc,
                                &cell_fields,
                                &mut trigrams,
                                &mut tokens,
                                &mut token_positions,
                                &mut fields,
                            );
                            entry_doc_lens.push(ctok_len);
                            total_tokens += u64::from(ctok_len);

                            has_table_ids.push(cell_id);
                            in_table_ids.push(cell_id);
                            if cell_has_eq {
                                has_equation_ids.push(cell_id);
                            }

                            entries.push(IndexedEntry {
                                id: cell_id,
                                section: s_idx,
                                paragraph: p_idx,
                                table_cell: Some((t_idx, r_idx, c_idx)),
                                location: cloc,
                                text: ctext,
                                text_lower: ctext_lower,
                                in_table: true,
                                has_table: true,
                                has_equation: cell_has_eq,
                                fields: cell_fields,
                                has_footnote: c_fn,
                                has_picture: c_pic,
                                style: cstyle,
                                controls: ccontrols,
                            });
                        }
                    }
                }
            }
            let end_id = entries.len() as u32;
            section_ranges.push((start_id, end_id));
        }

        let total = entries.len();
        let avg_doc_len = if total == 0 {
            1.0
        } else {
            (total_tokens as f64 / total as f64).max(1.0)
        };
        let has_table = BitSet::from_sorted_ids(total, &has_table_ids);
        let in_table = BitSet::from_sorted_ids(total, &in_table_ids);
        let has_equation = BitSet::from_sorted_ids(total, &has_equation_ids);

        // Build word-aligned BitSet postings per trigram
        let mut trigram_bitsets = HashMap::with_capacity(trigrams.len());
        for (tg, ids) in &trigrams {
            trigram_bitsets.insert(tg.clone(), BitSet::from_sorted_ids(total, ids));
        }

        // Build pre-indexed StyleIndex bitmaps
        let mut style_index = StyleIndex::with_len(total);
        for entry in &entries {
            let eid = entry.id as usize;
            if entry.style.bold {
                style_index.bold.set(eid);
            }
            if entry.style.italic {
                style_index.italic.set(eid);
            }
            if entry.style.underline {
                style_index.underline.set(eid);
            }
            if entry.style.strikeout {
                style_index.strikeout.set(eid);
            }
            if entry.has_footnote {
                style_index.has_footnote.set(eid);
            }
            if entry.has_picture {
                style_index.has_picture.set(eid);
            }
            for fname in &entry.style.font_names {
                style_index
                    .by_font_name
                    .entry(fname.clone())
                    .or_insert_with(|| BitSet::with_len(total))
                    .set(eid);
            }
            for &sz in &entry.style.font_sizes_tenths_pt {
                style_index
                    .by_font_size_tenths_pt
                    .entry(sz)
                    .or_insert_with(|| BitSet::with_len(total))
                    .set(eid);
            }
            for &rgb in &entry.style.text_colors {
                style_index
                    .by_text_color
                    .entry(rgb)
                    .or_insert_with(|| BitSet::with_len(total))
                    .set(eid);
            }
            for &al in &entry.style.alignments {
                style_index
                    .by_alignment
                    .entry(alignment_key(al).to_string())
                    .or_insert_with(|| BitSet::with_len(total))
                    .set(eid);
            }
            for &hl in &entry.style.heading_levels {
                style_index
                    .by_heading_level
                    .entry(hl)
                    .or_insert_with(|| BitSet::with_len(total))
                    .set(eid);
            }
            for &sid in &entry.style.style_ids {
                style_index
                    .by_style_id
                    .entry(sid)
                    .or_insert_with(|| BitSet::with_len(total))
                    .set(eid);
            }
            for &ck in &entry.controls {
                style_index
                    .by_control
                    .entry(ck)
                    .or_insert_with(|| BitSet::with_len(total))
                    .set(eid);
            }
        }

        Self {
            revision,
            entries,
            trigrams,
            trigram_bitsets,
            tokens,
            token_positions,
            fields,
            has_table,
            has_table_ids,
            in_table,
            in_table_ids,
            has_equation,
            has_equation_ids,
            section_ranges,
            entry_doc_lens,
            avg_doc_len,
            style_index,
            spatial: None,
        }
    }

    /// Builds a [`DocumentIndex`] and immediately attaches a [`SpatialIndex`] from `table`.
    pub fn build_with_spatial(doc: &Document, revision: u64, table: &TextSourceTable) -> Self {
        let mut idx = Self::build(doc, revision);
        idx.attach_spatial_index(table);
        idx
    }

    /// Attaches (or replaces) the layout-derived [`SpatialIndex`] from a [`TextSourceTable`].
    pub fn attach_spatial_index(&mut self, table: &TextSourceTable) {
        let spatial = SpatialIndex::from_text_source_table(table, Some(self));
        self.spatial = Some(spatial);
    }

    /// Builder-style helper to attach a [`SpatialIndex`] from a [`TextSourceTable`].
    pub fn with_spatial_index(mut self, table: &TextSourceTable) -> Self {
        self.attach_spatial_index(table);
        self
    }

    pub fn spatial_index(&self) -> Option<&SpatialIndex> {
        self.spatial.as_ref()
    }

    pub fn total_entries(&self) -> usize {
        self.entries.len()
    }

    pub fn trigram_count(&self) -> usize {
        self.trigrams.len()
    }

    pub fn token_count(&self) -> usize {
        self.tokens.len()
    }
}

fn push_unique<T: PartialEq>(vec: &mut Vec<T>, val: T) {
    if !vec.contains(&val) {
        vec.push(val);
    }
}

fn collect_controls_recursive(p: &Paragraph, out: &mut Vec<ControlKindFilter>) {
    for run in &p.runs {
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(_) => push_unique(out, ControlKindFilter::Table),
                InlineControl::Equation(_) => push_unique(out, ControlKindFilter::Equation),
                InlineControl::Picture(_) => push_unique(out, ControlKindFilter::Picture),
                InlineControl::Shape(sh) => {
                    push_unique(out, ControlKindFilter::Shape);
                    for cp in &sh.paragraphs {
                        collect_controls_recursive(cp, out);
                    }
                }
                InlineControl::TextBox(tb) => {
                    push_unique(out, ControlKindFilter::TextBox);
                    for cp in &tb.paragraphs {
                        collect_controls_recursive(cp, out);
                    }
                }
                InlineControl::Field(_) => push_unique(out, ControlKindFilter::Field),
                InlineControl::Footnote(fn_obj) => {
                    push_unique(out, ControlKindFilter::Footnote);
                    for cp in &fn_obj.paragraphs {
                        collect_controls_recursive(cp, out);
                    }
                }
                InlineControl::Chart(_) => push_unique(out, ControlKindFilter::Chart),
                InlineControl::Emf(_) => push_unique(out, ControlKindFilter::Emf),
                InlineControl::Tab
                | InlineControl::LineBreak
                | InlineControl::PageBreak
                | InlineControl::ColumnBreak => {}
            }
        }
    }
}

fn accumulate_para_style(doc: &Document, p: &Paragraph, meta: &mut EntryStyleMeta) {
    let ps = doc.doc_info.para_shape(p.para_shape_id);
    push_unique(&mut meta.alignments, ps.alignment);
    if ps.heading_kind == HeadingKind::Outline {
        push_unique(&mut meta.heading_levels, ps.heading_level);
    }
    push_unique(&mut meta.style_ids, p.style_id);

    let mut apply_cs = |cs_id: u16| {
        let cs = doc.doc_info.char_shape(cs_id);
        if cs.bold {
            meta.bold = true;
        }
        if cs.italic {
            meta.italic = true;
        }
        if cs.underline != UnderlineKind::None {
            meta.underline = true;
        }
        if cs.strikeout {
            meta.strikeout = true;
        }
        push_unique(
            &mut meta.font_sizes_tenths_pt,
            pt_to_tenths(cs.base_size.to_pt()),
        );
        push_unique(&mut meta.text_colors, color_to_rgb_u32(cs.text_color));
        // Index Hangul and Latin script font names
        let f_hangul = doc.doc_info.font_name(cs.font_ids[0]).to_lowercase();
        push_unique(&mut meta.font_names, f_hangul);
        if cs.font_ids[1] != cs.font_ids[0] {
            let f_latin = doc.doc_info.font_name(cs.font_ids[1]).to_lowercase();
            push_unique(&mut meta.font_names, f_latin);
        }
    };

    if p.runs.is_empty() {
        let fallback_cs = doc
            .doc_info
            .styles
            .iter()
            .find(|s| s.id == p.style_id)
            .map_or(0, |s| s.char_shape_id);
        apply_cs(fallback_cs);
    } else {
        for run in &p.runs {
            apply_cs(run.char_shape_id);
        }
    }
}

fn extract_para_style_and_controls(
    doc: &Document,
    p: &Paragraph,
) -> (EntryStyleMeta, Vec<ControlKindFilter>, bool, bool) {
    let mut meta = EntryStyleMeta::default();
    let mut controls = Vec::new();
    accumulate_para_style(doc, p, &mut meta);
    collect_controls_recursive(p, &mut controls);
    let has_fn = controls.contains(&ControlKindFilter::Footnote);
    let has_pic = controls.contains(&ControlKindFilter::Picture);
    (meta, controls, has_fn, has_pic)
}

fn extract_paragraphs_style_and_controls(
    doc: &Document,
    paragraphs: &[Paragraph],
) -> (EntryStyleMeta, Vec<ControlKindFilter>, bool, bool) {
    let mut meta = EntryStyleMeta::default();
    let mut controls = Vec::new();
    for p in paragraphs {
        accumulate_para_style(doc, p, &mut meta);
        collect_controls_recursive(p, &mut controls);
    }
    let has_fn = controls.contains(&ControlKindFilter::Footnote);
    let has_pic = controls.contains(&ControlKindFilter::Picture);
    (meta, controls, has_fn, has_pic)
}

#[allow(clippy::too_many_arguments)]
fn index_entry_postings(
    entry_id: u32,
    text_lower: &str,
    location: &str,
    entry_fields: &[(String, String)],
    trigrams: &mut HashMap<String, Vec<u32>>,
    tokens: &mut HashMap<String, Vec<u32>>,
    token_positions: &mut HashMap<String, Vec<(u32, Vec<u32>)>>,
    fields: &mut HashMap<String, Vec<FieldIndexEntry>>,
) -> u32 {
    // Index normalized tokens + positional occurrences
    let mut tok_count = 0u32;
    for (pos, tok) in tokenize_lower(text_lower).enumerate() {
        tok_count = tok_count.saturating_add(1);
        let list = tokens.entry(tok.to_string()).or_default();
        if list.last() != Some(&entry_id) {
            list.push(entry_id);
        }
        let pos_list = token_positions.entry(tok.to_string()).or_default();
        if let Some((last_id, positions)) = pos_list.last_mut()
            && *last_id == entry_id
        {
            positions.push(pos as u32);
        } else {
            pos_list.push((entry_id, vec![pos as u32]));
        }
    }

    // Index Unicode character trigrams
    let chars: Vec<char> = text_lower.chars().collect();
    if chars.len() >= 3 {
        for w in chars.windows(3) {
            let mut key = String::with_capacity(12);
            key.push(w[0]);
            key.push(w[1]);
            key.push(w[2]);
            let list = trigrams.entry(key).or_default();
            if list.last() != Some(&entry_id) {
                list.push(entry_id);
            }
        }
    }

    // Index fields
    for (name, value) in entry_fields {
        fields
            .entry(name.clone())
            .or_default()
            .push(FieldIndexEntry {
                entry_id,
                value: value.clone(),
                location: location.to_string(),
            });
    }
    tok_count
}

fn para_has_direct_equation(p: &Paragraph) -> bool {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Equation(_)) => return true,
            Some(InlineControl::TextBox(tb))
                if tb.paragraphs.iter().any(para_has_direct_equation) =>
            {
                return true;
            }
            Some(InlineControl::Shape(sh))
                if sh.paragraphs.iter().any(para_has_direct_equation) =>
            {
                return true;
            }
            Some(InlineControl::Footnote(fn_obj))
                if fn_obj.paragraphs.iter().any(para_has_direct_equation) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn collect_direct_fields(p: &Paragraph, out: &mut Vec<(String, String)>) {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Field(f)) => {
                let key = if !f.name.is_empty() {
                    f.name.clone()
                } else {
                    f.command.clone()
                };
                if !key.is_empty() {
                    out.push((key, f.text.clone()));
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for cp in &tb.paragraphs {
                    collect_direct_fields(cp, out);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for cp in &sh.paragraphs {
                    collect_direct_fields(cp, out);
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for cp in &fn_obj.paragraphs {
                    collect_direct_fields(cp, out);
                }
            }
            _ => {}
        }
    }
}

/// Splits lowercase text into normalized alphanumeric tokens (supports Hangul, CJK, Latin, digits).
pub fn tokenize_lower(text_lower: &str) -> impl Iterator<Item = &str> {
    text_lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

// ============================================================================
// 6. Query AST, Access Strategies, Plan & Explain Structures
// ============================================================================

/// Structured boolean query expression AST executed by [`QueryPlanner`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum QueryExpr {
    TextContains(String),
    ExactToken(String),
    RegexMatch(String),
    PhraseMatch(Vec<String>),
    Proximity {
        terms: Vec<String>,
        max_distance: usize,
    },
    FieldEquals {
        name: String,
        value: String,
    },
    InSection(usize),
    InTable,
    HasEquation,
    HasControl(ControlKindFilter),
    StyleMatches(StyleFilter),
    OnPage(usize),
    WithinRect {
        page: usize,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    And(Vec<QueryExpr>),
    Or(Vec<QueryExpr>),
    Not(Box<QueryExpr>),
}

/// Spec alias for [`QueryExpr`].
pub type QueryPredicate = QueryExpr;

impl PartialEq for QueryExpr {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::TextContains(a), Self::TextContains(b)) => a == b,
            (Self::ExactToken(a), Self::ExactToken(b)) => a == b,
            (Self::RegexMatch(a), Self::RegexMatch(b)) => a == b,
            (Self::PhraseMatch(a), Self::PhraseMatch(b)) => a == b,
            (
                Self::Proximity {
                    terms: t1,
                    max_distance: d1,
                },
                Self::Proximity {
                    terms: t2,
                    max_distance: d2,
                },
            ) => t1 == t2 && d1 == d2,
            (
                Self::FieldEquals {
                    name: n1,
                    value: v1,
                },
                Self::FieldEquals {
                    name: n2,
                    value: v2,
                },
            ) => n1 == n2 && v1 == v2,
            (Self::InSection(a), Self::InSection(b)) => a == b,
            (Self::InTable, Self::InTable) => true,
            (Self::HasEquation, Self::HasEquation) => true,
            (Self::HasControl(a), Self::HasControl(b)) => a == b,
            (Self::StyleMatches(a), Self::StyleMatches(b)) => a == b,
            (Self::OnPage(a), Self::OnPage(b)) => a == b,
            (
                Self::WithinRect {
                    page: p1,
                    x: x1,
                    y: y1,
                    w: w1,
                    h: h1,
                },
                Self::WithinRect {
                    page: p2,
                    x: x2,
                    y: y2,
                    w: w2,
                    h: h2,
                },
            ) => {
                p1 == p2
                    && f64_eq_bits(*x1) == f64_eq_bits(*x2)
                    && f64_eq_bits(*y1) == f64_eq_bits(*y2)
                    && f64_eq_bits(*w1) == f64_eq_bits(*w2)
                    && f64_eq_bits(*h1) == f64_eq_bits(*h2)
            }
            (Self::And(a), Self::And(b)) => a == b,
            (Self::Or(a), Self::Or(b)) => a == b,
            (Self::Not(a), Self::Not(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for QueryExpr {}

/// Execution strategy chosen by the cost-based [`QueryPlanner`] for a plan node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccessStrategy {
    TrigramIndexScan {
        trigram_count: usize,
        query: String,
    },
    RegexAnchorScan {
        anchors: Vec<String>,
        trigram_count: usize,
        pattern: String,
    },
    TokenIndexLookup {
        token: String,
    },
    PhrasePositionalScan {
        term_count: usize,
    },
    ProximityPositionalScan {
        term_count: usize,
        max_distance: usize,
    },
    FieldHashLookup {
        name: String,
        value: String,
    },
    SectionRangeScan {
        section: usize,
        start_id: u32,
        end_id: u32,
    },
    BitsetMaskScan {
        mask_name: String,
    },
    StyleBitmapScan {
        filter_summary: String,
    },
    SpatialIndexScan {
        page: usize,
    },
    LinearFallbackScan {
        reason: String,
    },
    GallopingIntersect,
    SortedUnion,
    Complement,
    AllEntries,
    EmptyResult,
}

impl AccessStrategy {
    fn label(&self) -> String {
        match self {
            Self::TrigramIndexScan { trigram_count, .. } => {
                format!("TrigramIndexScan(trigrams={trigram_count})")
            }
            Self::RegexAnchorScan {
                anchors,
                trigram_count,
                ..
            } => format!(
                "RegexAnchorScan(anchors={}, trigrams={trigram_count})",
                anchors.len()
            ),
            Self::TokenIndexLookup { .. } => "TokenIndexLookup".to_string(),
            Self::PhrasePositionalScan { term_count } => {
                format!("PhrasePositionalScan(terms={term_count})")
            }
            Self::ProximityPositionalScan {
                term_count,
                max_distance,
            } => format!("ProximityPositionalScan(terms={term_count}, dist={max_distance})"),
            Self::FieldHashLookup { .. } => "FieldHashLookup".to_string(),
            Self::SectionRangeScan {
                start_id, end_id, ..
            } => format!("SectionRangeScan({start_id}..{end_id})"),
            Self::BitsetMaskScan { mask_name } => format!("BitsetMaskScan({mask_name})"),
            Self::StyleBitmapScan { filter_summary } => {
                format!("StyleBitmapScan({filter_summary})")
            }
            Self::SpatialIndexScan { page } => format!("SpatialIndexScan(page={page})"),
            Self::LinearFallbackScan { reason } => format!("LinearFallbackScan({reason})"),
            Self::GallopingIntersect => "GallopingIntersect".to_string(),
            Self::SortedUnion => "SortedUnion".to_string(),
            Self::Complement => "Complement".to_string(),
            Self::AllEntries => "AllEntries".to_string(),
            Self::EmptyResult => "EmptyResult".to_string(),
        }
    }
}

/// Single node in a cost-estimated query execution tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanNode {
    pub strategy: AccessStrategy,
    pub predicate: String,
    pub estimated_rows: usize,
    pub selectivity: f64,
    pub estimated_cost: f64,
    pub children: Vec<PlanNode>,
}

impl PlanNode {
    fn format_explain(&self, depth: usize, out: &mut String) {
        for _ in 0..depth {
            out.push_str("  ");
        }
        if depth > 0 {
            out.push_str("-> ");
        }
        out.push_str(&format!(
            "{} [{}] (est_rows={}, selectivity={:.2}%, cost={:.2})\n",
            self.strategy.label(),
            self.predicate,
            self.estimated_rows,
            self.selectivity * 100.0,
            self.estimated_cost
        ));
        for child in &self.children {
            child.format_explain(depth + 1, out);
        }
    }
}

/// Complete cost-estimated query plan returned by [`QueryPlanner::plan`] and [`QueryResult`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryPlan {
    pub root: PlanNode,
    pub total_entries: usize,
    pub index_revision: u64,
}

impl QueryPlan {
    /// Formats the execution plan as a human-readable `EXPLAIN` tree showing access paths,
    /// predicate pushdown ordering, cardinality estimates, selectivity percentages, and costs.
    pub fn explain(&self) -> String {
        let mut out = format!(
            "QUERY PLAN (rev={}, total_entries={}):\n",
            self.index_revision, self.total_entries
        );
        self.root.format_explain(0, &mut out);
        out
    }
}

/// Structured operator node inside [`ExplainPlan`] pairing cost estimates with actual execution metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainNode {
    pub operator: String,
    pub strategy: AccessStrategy,
    pub predicate: String,
    pub estimated_rows: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_rows: Option<usize>,
    pub selectivity: f64,
    pub estimated_cost: f64,
    pub index_hits: usize,
    pub children: Vec<ExplainNode>,
}

impl ExplainNode {
    fn format_text(&self, depth: usize, out: &mut String) {
        for _ in 0..depth {
            out.push_str("  ");
        }
        if depth > 0 {
            out.push_str("-> ");
        }
        let actual = match self.actual_rows {
            Some(n) => format!(", actual_rows={n}"),
            None => String::new(),
        };
        out.push_str(&format!(
            "{} [{}] (est_rows={}{actual}, selectivity={:.2}%, cost={:.2}, index_hits={})\n",
            self.operator,
            self.predicate,
            self.estimated_rows,
            self.selectivity * 100.0,
            self.estimated_cost,
            self.index_hits,
        ));
        for ch in &self.children {
            ch.format_text(depth + 1, out);
        }
    }
}

/// Structured JSON/text `EXPLAIN` output produced by [`QueryPlanner::explain`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainPlan {
    pub index_revision: u64,
    pub total_entries: usize,
    pub cache_hit: bool,
    pub rewritten_predicate: String,
    pub estimated_total_cost: f64,
    pub estimated_rows: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_rows: Option<usize>,
    pub index_hits: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_us: Option<u64>,
    pub root: ExplainNode,
}

impl ExplainPlan {
    /// Renders a human-readable multi-line `EXPLAIN` report.
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "EXPLAIN PLAN (rev={}, total_entries={}, cache_hit={}, est_cost={:.2}, est_rows={}",
            self.index_revision,
            self.total_entries,
            self.cache_hit,
            self.estimated_total_cost,
            self.estimated_rows,
        );
        if let Some(actual) = self.actual_rows {
            out.push_str(&format!(", actual_rows={actual}"));
        }
        out.push_str(&format!(", index_hits={}", self.index_hits));
        if let Some(us) = self.elapsed_us {
            out.push_str(&format!(", elapsed_us={us}"));
        }
        out.push_str("):\n");
        self.root.format_text(0, &mut out);
        out
    }

    /// Serializes the structured [`ExplainPlan`] to pretty JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Execution options for [`QueryPlanner::run_query_with_options`] and [`DocumentCore::run_query_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryOptions {
    pub limit: Option<usize>,
    pub offset: usize,
    pub sort_by_score: bool,
}

/// A [`SearchHit`] paired with its Okapi BM25 / TF-IDF relevance score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredSearchHit {
    pub hit: SearchHit,
    pub score: f64,
}

/// Spec alias for [`ScoredSearchHit`].
pub type Bm25Result = ScoredSearchHit;

/// Result of executing a [`QueryExpr`] through [`QueryPlanner`] or [`DocumentCore`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResult {
    pub hits: Vec<SearchHit>,
    #[serde(default)]
    pub scored_hits: Vec<ScoredSearchHit>,
    pub plan: QueryPlan,
    pub elapsed_us: u64,
    #[serde(default)]
    pub cache_hit: bool,
}

// ============================================================================
// 7. Algebraic Query Rewriter (Contradiction, Absorption, De Morgan)
// ============================================================================

/// Algebraic query rewrite pass executed prior to cost estimation.
///
/// Transformations performed:
/// - Flattens nested `And` / `Or` trees
/// - Deduplicates identical predicates while preserving first-seen order
/// - Simplifies double negation `Not(Not(x)) -> x`, `Not(Empty) -> All`, `Not(All) -> Empty`
/// - De Morgan pushdown: `Not(Or([a, b, ...])) -> And([Not(a), Not(b), ...])` so negated
///   disjunctions execute via fast index intersection
/// - Absorption laws: `And([a, Or([a, b])]) -> a` and `Or([a, And([a, b])]) -> a`
/// - Eliminates identity elements (`And([])` in `And`, `Or([])` in `Or`) and folds absorbing
///   elements (`Or([])` in `And`, `And([])` in `Or`)
/// - Detects static contradictions (`InSection(0) & InSection(1)`, `x & Not(x)`, conflicting
///   `StyleMatches` booleans/ranges, empty phrases/regexes) -> canonical empty `Or([])` (0 cost)
/// - Detects static tautologies (`x | Not(x)`) -> `And([])`
pub fn rewrite_query(expr: &QueryExpr) -> QueryExpr {
    match expr {
        QueryExpr::TextContains(q) if q.is_empty() => QueryExpr::Or(Vec::new()),
        QueryExpr::ExactToken(t) if t.trim().is_empty() => QueryExpr::Or(Vec::new()),
        QueryExpr::PhraseMatch(terms) => {
            let norm: Vec<String> = terms
                .iter()
                .flat_map(|t| {
                    tokenize_lower(&t.to_lowercase())
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .collect();
            if norm.is_empty() {
                QueryExpr::Or(Vec::new())
            } else if norm.len() == 1 {
                QueryExpr::ExactToken(norm[0].clone())
            } else {
                QueryExpr::PhraseMatch(norm)
            }
        }
        QueryExpr::Proximity {
            terms,
            max_distance,
        } => {
            let norm: Vec<String> = terms
                .iter()
                .flat_map(|t| {
                    tokenize_lower(&t.to_lowercase())
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .collect();
            if norm.is_empty() {
                QueryExpr::Or(Vec::new())
            } else if norm.len() == 1 {
                QueryExpr::ExactToken(norm[0].clone())
            } else {
                QueryExpr::Proximity {
                    terms: norm,
                    max_distance: *max_distance,
                }
            }
        }
        QueryExpr::StyleMatches(f) => {
            if f.is_contradictory() {
                QueryExpr::Or(Vec::new())
            } else if f.is_empty() {
                QueryExpr::And(Vec::new())
            } else {
                QueryExpr::StyleMatches(f.clone())
            }
        }
        QueryExpr::WithinRect { w, h, .. }
            if *w < 0.0 || *h < 0.0 || !w.is_finite() || !h.is_finite() =>
        {
            QueryExpr::Or(Vec::new())
        }
        QueryExpr::Not(inner) => match rewrite_query(inner) {
            QueryExpr::Not(grandchild) => *grandchild,
            QueryExpr::Or(v) if v.is_empty() => QueryExpr::And(Vec::new()),
            QueryExpr::And(v) if v.is_empty() => QueryExpr::Or(Vec::new()),
            // De Morgan pushdown: Not(Or(a, b)) -> And(Not(a), Not(b))
            QueryExpr::Or(parts) => {
                let negated = parts
                    .into_iter()
                    .map(|p| QueryExpr::Not(Box::new(p)))
                    .collect();
                rewrite_query(&QueryExpr::And(negated))
            }
            other => QueryExpr::Not(Box::new(other)),
        },
        QueryExpr::And(parts) => {
            let mut flat = Vec::with_capacity(parts.len());
            for p in parts {
                match rewrite_query(p) {
                    // Empty Or([]) is false -> absorbing element of And
                    QueryExpr::Or(v) if v.is_empty() => return QueryExpr::Or(Vec::new()),
                    // Empty And([]) is true -> identity element of And
                    QueryExpr::And(v) if v.is_empty() => {}
                    // Flatten nested And
                    QueryExpr::And(nested) => flat.extend(nested),
                    other => flat.push(other),
                }
            }

            // Deduplicate identical predicates preserving order
            let mut deduped: Vec<QueryExpr> = Vec::with_capacity(flat.len());
            for item in flat {
                if !deduped.contains(&item) {
                    deduped.push(item);
                }
            }

            // Absorption law: And([a, Or([a, b, ...])]) -> drop the redundant Or
            let snapshot = deduped.clone();
            deduped.retain(|item| {
                if let QueryExpr::Or(or_parts) = item {
                    !or_parts.iter().any(|op| snapshot.contains(op))
                } else {
                    true
                }
            });

            // Static contradiction check 1: multiple distinct InSection(a) & InSection(b)
            let mut seen_section: Option<usize> = None;
            for item in &deduped {
                if let QueryExpr::InSection(s) = item {
                    if let Some(prev) = seen_section {
                        if prev != *s {
                            return QueryExpr::Or(Vec::new());
                        }
                    } else {
                        seen_section = Some(*s);
                    }
                }
            }

            // Static contradiction check 2: x AND Not(x)
            for item in &deduped {
                if let QueryExpr::Not(inner) = item
                    && deduped.contains(inner.as_ref())
                {
                    return QueryExpr::Or(Vec::new());
                }
            }

            // Static contradiction check 3: conflicting StyleMatches filters
            let style_filters: Vec<&StyleFilter> = deduped
                .iter()
                .filter_map(|item| match item {
                    QueryExpr::StyleMatches(f) => Some(f),
                    _ => None,
                })
                .collect();
            for i in 0..style_filters.len() {
                for j in (i + 1)..style_filters.len() {
                    if style_filters[i].conflicts_with(style_filters[j]) {
                        return QueryExpr::Or(Vec::new());
                    }
                }
            }

            match deduped.len() {
                0 => QueryExpr::And(Vec::new()),
                1 => deduped.remove(0),
                _ => QueryExpr::And(deduped),
            }
        }
        QueryExpr::Or(parts) => {
            let mut flat = Vec::with_capacity(parts.len());
            for p in parts {
                match rewrite_query(p) {
                    // Empty And([]) is true -> absorbing element of Or
                    QueryExpr::And(v) if v.is_empty() => return QueryExpr::And(Vec::new()),
                    // Empty Or([]) is false -> identity element of Or
                    QueryExpr::Or(v) if v.is_empty() => {}
                    // Flatten nested Or
                    QueryExpr::Or(nested) => flat.extend(nested),
                    other => flat.push(other),
                }
            }

            let mut deduped: Vec<QueryExpr> = Vec::with_capacity(flat.len());
            for item in flat {
                if !deduped.contains(&item) {
                    deduped.push(item);
                }
            }

            // Absorption law: Or([a, And([a, b, ...])]) -> drop the redundant And
            let snapshot = deduped.clone();
            deduped.retain(|item| {
                if let QueryExpr::And(and_parts) = item {
                    !and_parts.iter().any(|ap| snapshot.contains(ap))
                } else {
                    true
                }
            });

            // Static tautology check: x OR Not(x)
            for item in &deduped {
                if let QueryExpr::Not(inner) = item
                    && deduped.contains(inner.as_ref())
                {
                    return QueryExpr::And(Vec::new());
                }
            }

            match deduped.len() {
                0 => QueryExpr::Or(Vec::new()),
                1 => deduped.remove(0),
                _ => QueryExpr::Or(deduped),
            }
        }
        other => other.clone(),
    }
}

// ============================================================================
// 8. FNV-1a Canonical Hash & Revision-Keyed LRU QueryCache
// ============================================================================

/// Fast zero-allocation 64-bit FNV-1a hasher for query cache keys.
struct Fnv1a64 {
    state: u64,
}

impl Fnv1a64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    #[inline]
    fn new() -> Self {
        Self {
            state: Self::OFFSET_BASIS,
        }
    }

    #[inline]
    fn write_byte(&mut self, b: u8) {
        self.state ^= u64::from(b);
        self.state = self.state.wrapping_mul(Self::PRIME);
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_byte(b);
        }
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_str(&mut self, s: &str) {
        self.write_u64(s.len() as u64);
        self.write_bytes(s.as_bytes());
    }

    #[inline]
    fn write_opt_bool(&mut self, v: Option<bool>) {
        match v {
            None => self.write_byte(0),
            Some(false) => self.write_byte(1),
            Some(true) => self.write_byte(2),
        }
    }

    #[inline]
    fn finish(self) -> u64 {
        self.state
    }
}

fn hash_style_filter(h: &mut Fnv1a64, f: &StyleFilter) {
    h.write_opt_bool(f.bold);
    h.write_opt_bool(f.italic);
    h.write_opt_bool(f.underline);
    h.write_opt_bool(f.strikeout);
    match &f.font_name {
        Some(s) => {
            h.write_byte(1);
            h.write_str(s);
        }
        None => h.write_byte(0),
    }
    match f.font_size_range_pt {
        Some((lo, hi)) => {
            h.write_byte(1);
            h.write_u64(f64_eq_bits(lo));
            h.write_u64(f64_eq_bits(hi));
        }
        None => h.write_byte(0),
    }
    match f.text_color {
        Some(c) => {
            h.write_byte(1);
            h.write_u64(u64::from(color_to_rgb_u32(c)));
        }
        None => h.write_byte(0),
    }
    match f.alignment {
        Some(a) => {
            h.write_byte(1);
            h.write_str(alignment_key(a));
        }
        None => h.write_byte(0),
    }
    match f.heading_level {
        Some(l) => {
            h.write_byte(1);
            h.write_byte(l);
        }
        None => h.write_byte(0),
    }
    match f.style_id {
        Some(s) => {
            h.write_byte(1);
            h.write_u64(u64::from(s));
        }
        None => h.write_byte(0),
    }
    h.write_opt_bool(f.in_table);
    h.write_opt_bool(f.has_footnote);
    h.write_opt_bool(f.has_equation);
    h.write_opt_bool(f.has_picture);
}

fn hash_query_expr(h: &mut Fnv1a64, expr: &QueryExpr) {
    match expr {
        QueryExpr::TextContains(s) => {
            h.write_byte(1);
            h.write_str(s);
        }
        QueryExpr::ExactToken(s) => {
            h.write_byte(2);
            h.write_str(s);
        }
        QueryExpr::FieldEquals { name, value } => {
            h.write_byte(3);
            h.write_str(name);
            h.write_str(value);
        }
        QueryExpr::InSection(sec) => {
            h.write_byte(4);
            h.write_u64(*sec as u64);
        }
        QueryExpr::InTable => h.write_byte(5),
        QueryExpr::HasEquation => h.write_byte(6),
        QueryExpr::And(parts) => {
            h.write_byte(7);
            h.write_u64(parts.len() as u64);
            for p in parts {
                hash_query_expr(h, p);
            }
        }
        QueryExpr::Or(parts) => {
            h.write_byte(8);
            h.write_u64(parts.len() as u64);
            for p in parts {
                hash_query_expr(h, p);
            }
        }
        QueryExpr::Not(inner) => {
            if let QueryExpr::Not(grandchild) = inner.as_ref() {
                hash_query_expr(h, grandchild);
            } else {
                h.write_byte(9);
                hash_query_expr(h, inner);
            }
        }
        QueryExpr::RegexMatch(pat) => {
            h.write_byte(10);
            h.write_str(pat);
        }
        QueryExpr::PhraseMatch(terms) => {
            h.write_byte(11);
            h.write_u64(terms.len() as u64);
            for t in terms {
                h.write_str(t);
            }
        }
        QueryExpr::Proximity {
            terms,
            max_distance,
        } => {
            h.write_byte(12);
            h.write_u64(*max_distance as u64);
            h.write_u64(terms.len() as u64);
            for t in terms {
                h.write_str(t);
            }
        }
        QueryExpr::HasControl(kind) => {
            h.write_byte(13);
            h.write_byte(*kind as u8);
        }
        QueryExpr::StyleMatches(filter) => {
            h.write_byte(14);
            hash_style_filter(h, filter);
        }
        QueryExpr::OnPage(page) => {
            h.write_byte(15);
            h.write_u64(*page as u64);
        }
        QueryExpr::WithinRect {
            page,
            x,
            y,
            w,
            h: rh,
        } => {
            h.write_byte(16);
            h.write_u64(*page as u64);
            h.write_u64(f64_eq_bits(*x));
            h.write_u64(f64_eq_bits(*y));
            h.write_u64(f64_eq_bits(*w));
            h.write_u64(f64_eq_bits(*rh));
        }
    }
}

/// Computes a deterministic 64-bit FNV-1a hash of `(expr, opts)` for O(1) query caching.
#[inline]
pub fn canonical_query_hash(expr: &QueryExpr, opts: &QueryOptions) -> u64 {
    let mut h = Fnv1a64::new();
    hash_query_expr(&mut h, expr);
    match opts.limit {
        Some(l) => {
            h.write_byte(1);
            h.write_u64(l as u64);
        }
        None => h.write_byte(0),
    }
    h.write_u64(opts.offset as u64);
    h.write_byte(u8::from(opts.sort_by_score));
    h.finish()
}

/// Telemetry counters for [`QueryCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
    pub capacity: usize,
    pub cached_revision: Option<u64>,
}

#[derive(Debug, Clone)]
struct QueryCacheEntry {
    expr: QueryExpr,
    opts: QueryOptions,
    result: Arc<QueryResult>,
    last_used: u64,
}

/// Revision-keyed LRU cache for [`QueryResult`] keyed by `(revision, canonical_query_hash_u64)`.
#[derive(Debug, Clone)]
pub struct QueryCache {
    entries: HashMap<(u64, u64), QueryCacheEntry>,
    cached_revision: Option<u64>,
    capacity: usize,
    clock: u64,
    hits: u64,
    misses: u64,
}

impl Default for QueryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryCache {
    pub const DEFAULT_CAPACITY: usize = 128;

    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            cached_revision: None,
            capacity,
            clock: 0,
            hits: 0,
            misses: 0,
        }
    }

    /// Looks up a cached [`QueryResult`] for `(revision, expr, opts)` in O(1) time.
    pub fn get(
        &mut self,
        revision: u64,
        expr: &QueryExpr,
        opts: &QueryOptions,
    ) -> Option<Arc<QueryResult>> {
        if self.cached_revision != Some(revision) {
            self.entries.clear();
            self.cached_revision = Some(revision);
            self.misses += 1;
            return None;
        }
        let key = (revision, canonical_query_hash(expr, opts));
        if let Some(entry) = self.entries.get_mut(&key)
            && entry.expr == *expr
            && entry.opts == *opts
        {
            self.clock += 1;
            entry.last_used = self.clock;
            self.hits += 1;
            return Some(Arc::clone(&entry.result));
        }
        self.misses += 1;
        None
    }

    /// Inserts `result` into the revision-keyed LRU cache, evicting the least-recently-used entry
    /// if the cache is at capacity.
    pub fn insert(
        &mut self,
        revision: u64,
        expr: QueryExpr,
        opts: QueryOptions,
        result: Arc<QueryResult>,
    ) {
        if self.capacity == 0 {
            return;
        }
        if self.cached_revision != Some(revision) {
            self.entries.clear();
            self.cached_revision = Some(revision);
        }
        let key = (revision, canonical_query_hash(&expr, &opts));
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| *k)
        {
            self.entries.remove(&lru_key);
        }
        self.clock += 1;
        self.entries.insert(
            key,
            QueryCacheEntry {
                expr,
                opts,
                result,
                last_used: self.clock,
            },
        );
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.cached_revision = None;
    }

    pub fn stats(&self) -> QueryCacheStats {
        QueryCacheStats {
            hits: self.hits,
            misses: self.misses,
            entries: self.entries.len(),
            capacity: self.capacity,
            cached_revision: self.cached_revision,
        }
    }
}

// ============================================================================
// 9. Fluent QueryBuilder DX API
// ============================================================================

/// Fluent Query Builder DX API returned by [`DocumentCore::query`].
///
/// # Example
/// ```
/// use hwp2x::DocumentBuilder;
///
/// let core = DocumentBuilder::new()
///     .table_from_rows(["항목", "금액"], [["합계 요약", "12000"]])
///     .build_core();
///
/// let res = core
///     .query()
///     .in_section(0)
///     .in_table()
///     .contains("합계")
///     .ranked()
///     .limit(20)
///     .execute();
/// assert_eq!(res.hits.len(), 1);
/// assert!(res.scored_hits[0].score > 0.0);
/// ```
pub struct QueryBuilder<'a> {
    core: &'a DocumentCore,
    predicates: Vec<QueryExpr>,
    options: QueryOptions,
}

impl<'a> QueryBuilder<'a> {
    pub fn new(core: &'a DocumentCore) -> Self {
        Self {
            core,
            predicates: Vec::new(),
            options: QueryOptions::default(),
        }
    }

    pub fn in_section(mut self, section: usize) -> Self {
        self.predicates.push(QueryExpr::InSection(section));
        self
    }

    pub fn in_table(mut self) -> Self {
        self.predicates.push(QueryExpr::InTable);
        self
    }

    pub fn has_equation(mut self) -> Self {
        self.predicates.push(QueryExpr::HasEquation);
        self
    }

    pub fn has_control(mut self, kind: ControlKindFilter) -> Self {
        self.predicates.push(QueryExpr::HasControl(kind));
        self
    }

    pub fn contains(mut self, text: impl Into<String>) -> Self {
        self.predicates.push(QueryExpr::TextContains(text.into()));
        self
    }

    pub fn exact_token(mut self, token: impl Into<String>) -> Self {
        self.predicates.push(QueryExpr::ExactToken(token.into()));
        self
    }

    pub fn regex_match(mut self, pattern: impl Into<String>) -> Self {
        self.predicates.push(QueryExpr::RegexMatch(pattern.into()));
        self
    }

    pub fn phrase<I, S>(mut self, terms: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.predicates.push(QueryExpr::PhraseMatch(
            terms.into_iter().map(Into::into).collect(),
        ));
        self
    }

    pub fn proximity<I, S>(mut self, terms: I, max_distance: usize) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.predicates.push(QueryExpr::Proximity {
            terms: terms.into_iter().map(Into::into).collect(),
            max_distance,
        });
        self
    }

    pub fn style_matches(mut self, filter: StyleFilter) -> Self {
        self.predicates.push(QueryExpr::StyleMatches(filter));
        self
    }

    pub fn on_page(mut self, page: usize) -> Self {
        self.predicates.push(QueryExpr::OnPage(page));
        self
    }

    pub fn within_rect(mut self, page: usize, x: f64, y: f64, w: f64, h: f64) -> Self {
        self.predicates
            .push(QueryExpr::WithinRect { page, x, y, w, h });
        self
    }

    pub fn field_equals(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.predicates.push(QueryExpr::FieldEquals {
            name: name.into(),
            value: value.into(),
        });
        self
    }

    pub fn not(mut self, expr: QueryExpr) -> Self {
        self.predicates.push(QueryExpr::Not(Box::new(expr)));
        self
    }

    pub fn or(mut self, exprs: Vec<QueryExpr>) -> Self {
        self.predicates.push(QueryExpr::Or(exprs));
        self
    }

    pub fn and(mut self, expr: QueryExpr) -> Self {
        self.predicates.push(expr);
        self
    }

    pub fn filter(mut self, expr: QueryExpr) -> Self {
        self.predicates.push(expr);
        self
    }

    pub fn limit(mut self, limit: usize) -> Self {
        self.options.limit = Some(limit);
        self
    }

    pub fn offset(mut self, offset: usize) -> Self {
        self.options.offset = offset;
        self
    }

    pub fn sort_by_score(mut self, enabled: bool) -> Self {
        self.options.sort_by_score = enabled;
        self
    }

    /// Shorthand for `.sort_by_score(true)` (BM25 relevance ranking).
    pub fn ranked(mut self) -> Self {
        self.options.sort_by_score = true;
        self
    }

    /// Builds the composite [`QueryExpr`] from all chained predicates.
    pub fn build_expr(&self) -> QueryExpr {
        match self.predicates.len() {
            0 => QueryExpr::And(Vec::new()),
            1 => self.predicates[0].clone(),
            _ => QueryExpr::And(self.predicates.clone()),
        }
    }

    /// Produces the cost-estimated [`QueryPlan`] (after algebraic rewrite) without executing.
    pub fn plan(&self) -> QueryPlan {
        let expr = self.build_expr();
        self.core.plan_query(&expr)
    }

    /// Produces a full [`ExplainPlan`] with estimated & actual rows, index hits, and cache info.
    pub fn explain(&self) -> ExplainPlan {
        let expr = self.build_expr();
        let idx = self.core.document_index();
        let planner = QueryPlanner::new(&idx);
        planner.explain(&expr)
    }

    /// Executes the built query through [`DocumentCore`]'s revision-keyed LRU query cache.
    pub fn execute(&self) -> QueryResult {
        let expr = self.build_expr();
        self.core.run_query_with_options(&expr, &self.options)
    }

    /// Executes the built query returning an O(1) shared `Arc<QueryResult>` on cache hit.
    pub fn execute_shared(&self) -> Arc<QueryResult> {
        let expr = self.build_expr();
        self.core
            .run_query_with_options_shared(&expr, &self.options)
    }

    /// Executes the built query and returns BM25-scored hits directly.
    pub fn execute_scored(&self) -> Vec<ScoredSearchHit> {
        let mut opts = self.options.clone();
        opts.sort_by_score = true;
        let expr = self.build_expr();
        self.core.run_query_with_options(&expr, &opts).scored_hits
    }
}

// ============================================================================
// 10. BM25 + Phrase/Proximity Relevance Scoring
// ============================================================================

/// Positive terms extracted from a [`QueryExpr`] for Okapi BM25 + phrase/proximity scoring.
#[derive(Default)]
struct ScoringTerms {
    exact_tokens: Vec<String>,
    substrings: Vec<(String, Vec<String>)>,
    phrases: Vec<Vec<String>>,
    proximities: Vec<(Vec<String>, usize)>,
    regexes: Vec<BoundedRegex>,
    field_equals: Vec<(String, String)>,
}

impl ScoringTerms {
    fn is_empty(&self) -> bool {
        self.exact_tokens.is_empty()
            && self.substrings.is_empty()
            && self.phrases.is_empty()
            && self.proximities.is_empty()
            && self.regexes.is_empty()
            && self.field_equals.is_empty()
    }
}

fn extract_scoring_terms(expr: &QueryExpr, out: &mut ScoringTerms) {
    match expr {
        QueryExpr::TextContains(q) => {
            let lower = q.to_lowercase();
            if !lower.is_empty() {
                let sub_tokens: Vec<String> =
                    tokenize_lower(&lower).map(ToString::to_string).collect();
                out.substrings.push((lower, sub_tokens));
            }
        }
        QueryExpr::ExactToken(tok) => {
            let norm = tok.trim().to_lowercase();
            if !norm.is_empty() {
                out.exact_tokens.push(norm);
            }
        }
        QueryExpr::PhraseMatch(terms) => {
            if !terms.is_empty() {
                out.phrases.push(terms.clone());
            }
        }
        QueryExpr::Proximity {
            terms,
            max_distance,
        } => {
            if !terms.is_empty() {
                out.proximities.push((terms.clone(), *max_distance));
            }
        }
        QueryExpr::RegexMatch(pat) => {
            if let Ok(re) = BoundedRegex::compile(pat) {
                out.regexes.push(re);
            }
        }
        QueryExpr::FieldEquals { name, value } => {
            out.field_equals.push((name.clone(), value.clone()));
        }
        QueryExpr::And(parts) | QueryExpr::Or(parts) => {
            for p in parts {
                extract_scoring_terms(p, out);
            }
        }
        QueryExpr::Not(_)
        | QueryExpr::InSection(_)
        | QueryExpr::InTable
        | QueryExpr::HasEquation
        | QueryExpr::HasControl(_)
        | QueryExpr::StyleMatches(_)
        | QueryExpr::OnPage(_)
        | QueryExpr::WithinRect { .. } => {}
    }
}

// ============================================================================
// 11. Cost-Based QueryPlanner & Executor
// ============================================================================

/// Internal executable plan node paired with the exact reordered [`QueryExpr`]
/// and any precompiled regex / style bitmap.
struct CompiledNode {
    plan: PlanNode,
    expr: QueryExpr,
    compiled_regex: Option<BoundedRegex>,
    style_bitset: Option<BitSet>,
    children: Vec<CompiledNode>,
}

/// Cost-based query planner and executor operating on a [`DocumentIndex`].
pub struct QueryPlanner<'a> {
    index: &'a DocumentIndex,
}

impl<'a> QueryPlanner<'a> {
    pub fn new(index: &'a DocumentIndex) -> Self {
        Self { index }
    }

    /// Builds a cost-estimated [`QueryPlan`] after running [`rewrite_query`] and reordering
    /// `And` branches by ascending cost.
    pub fn plan(&self, expr: &QueryExpr) -> QueryPlan {
        let rewritten = rewrite_query(expr);
        let compiled = self.compile(&rewritten);
        QueryPlan {
            root: compiled.plan,
            total_entries: self.index.total_entries(),
            index_revision: self.index.revision,
        }
    }

    /// Builds an [`ExplainPlan`] without executing the query (`actual_rows: None`).
    pub fn explain_plan_only(&self, expr: &QueryExpr) -> ExplainPlan {
        let rewritten = rewrite_query(expr);
        let compiled = self.compile(&rewritten);
        let root = Self::plan_node_to_explain_only(&compiled.plan);
        ExplainPlan {
            index_revision: self.index.revision,
            total_entries: self.index.total_entries(),
            cache_hit: false,
            rewritten_predicate: compiled.plan.predicate.clone(),
            estimated_total_cost: compiled.plan.estimated_cost,
            estimated_rows: compiled.plan.estimated_rows,
            actual_rows: None,
            index_hits: 0,
            elapsed_us: None,
            root,
        }
    }

    /// Plans and executes `expr`, returning a complete structured [`ExplainPlan`] with
    /// estimated vs actual rows, chosen operators, index hits, and execution timing.
    pub fn explain(&self, expr: &QueryExpr) -> ExplainPlan {
        let timer = QueryTimer::start();
        let rewritten = rewrite_query(expr);
        let compiled = self.compile(&rewritten);
        let (ids, root) = self.eval_compiled_with_explain(&compiled);
        let elapsed_us = timer.elapsed_us();
        ExplainPlan {
            index_revision: self.index.revision,
            total_entries: self.index.total_entries(),
            cache_hit: false,
            rewritten_predicate: compiled.plan.predicate.clone(),
            estimated_total_cost: compiled.plan.estimated_cost,
            estimated_rows: compiled.plan.estimated_rows,
            actual_rows: Some(ids.len()),
            index_hits: root.index_hits,
            elapsed_us: Some(elapsed_us),
            root,
        }
    }

    fn plan_node_to_explain_only(plan: &PlanNode) -> ExplainNode {
        ExplainNode {
            operator: plan.strategy.label(),
            strategy: plan.strategy.clone(),
            predicate: plan.predicate.clone(),
            estimated_rows: plan.estimated_rows,
            actual_rows: None,
            selectivity: plan.selectivity,
            estimated_cost: plan.estimated_cost,
            index_hits: 0,
            children: plan
                .children
                .iter()
                .map(Self::plan_node_to_explain_only)
                .collect(),
        }
    }

    /// Plans and executes `expr` against the index with default [`QueryOptions`].
    pub fn run_query(&self, expr: &QueryExpr) -> QueryResult {
        self.run_query_with_options(expr, &QueryOptions::default())
    }

    /// Plans and executes `expr` against the index using BM25 + phrase/proximity scoring,
    /// optional score sorting, and pagination (`offset` / `limit`).
    pub fn run_query_with_options(&self, expr: &QueryExpr, opts: &QueryOptions) -> QueryResult {
        let timer = QueryTimer::start();
        let rewritten = rewrite_query(expr);
        let compiled = self.compile(&rewritten);
        let matched_ids = self.eval_compiled(&compiled);
        let needle_hint = extract_primary_needle(&rewritten);

        let mut terms = ScoringTerms::default();
        extract_scoring_terms(&rewritten, &mut terms);
        let matched_count = matched_ids.len().max(1);

        let mut scored_pairs: Vec<(u32, ScoredSearchHit)> = matched_ids
            .into_iter()
            .filter_map(|id| {
                let entry = self.index.entries.get(id as usize)?;
                let score = self.score_entry_bm25(id, entry, &terms, matched_count);
                let hit = entry_to_search_hit(entry, needle_hint.as_deref(), &terms.regexes);
                Some((id, ScoredSearchHit { hit, score }))
            })
            .collect();

        if opts.sort_by_score {
            scored_pairs.sort_by(|(id_a, a), (id_b, b)| {
                b.score.total_cmp(&a.score).then_with(|| id_a.cmp(id_b))
            });
        }

        let sliced = scored_pairs
            .into_iter()
            .skip(opts.offset)
            .take(opts.limit.unwrap_or(usize::MAX));

        let mut scored_hits = Vec::new();
        let mut hits = Vec::new();
        for (_, sh) in sliced {
            hits.push(sh.hit.clone());
            scored_hits.push(sh);
        }

        let elapsed_us = timer.elapsed_us();
        QueryResult {
            hits,
            scored_hits,
            plan: QueryPlan {
                root: compiled.plan,
                total_entries: self.index.total_entries(),
                index_revision: self.index.revision,
            },
            elapsed_us,
            cache_hit: false,
        }
    }

    /// Executes `expr` and returns BM25-scored [`ScoredSearchHit`]s.
    pub fn run_query_scored(&self, expr: &QueryExpr, opts: &QueryOptions) -> Vec<ScoredSearchHit> {
        self.run_query_with_options(expr, opts).scored_hits
    }

    /// Computes Okapi BM25 relevance score (`k1 = 1.2`, `b = 0.75`) plus phrase/proximity bonuses.
    fn score_entry_bm25(
        &self,
        entry_id: u32,
        entry: &IndexedEntry,
        terms: &ScoringTerms,
        matched_count: usize,
    ) -> f64 {
        if terms.is_empty() {
            return 1.0;
        }
        const K1: f64 = 1.2;
        const B: f64 = 0.75;

        let n_docs = self.index.entries.len().max(1) as f64;
        let doc_len = self
            .index
            .entry_doc_lens
            .get(entry_id as usize)
            .copied()
            .unwrap_or(1)
            .max(1) as f64;
        let avg_dl = self.index.avg_doc_len.max(1.0);
        let len_norm = K1 * (1.0 - B + B * (doc_len / avg_dl));

        let bm25_term = |tf: f64, df: f64| -> f64 {
            let idf = (1.0 + (n_docs - df + 0.5) / (df + 0.5)).ln();
            idf * (tf * (K1 + 1.0)) / (tf + len_norm)
        };

        let mut score = 0.0_f64;

        for tok in &terms.exact_tokens {
            let tf = tokenize_lower(&entry.text_lower)
                .filter(|w| *w == tok)
                .count() as f64;
            if tf > 0.0 {
                let df = self.index.tokens.get(tok).map_or(1, Vec::len).max(1) as f64;
                score += bm25_term(tf, df);
            }
        }

        for (needle, sub_tokens) in &terms.substrings {
            let sub_tf = entry.text_lower.matches(needle.as_str()).count() as f64;
            if sub_tokens.is_empty() {
                if sub_tf > 0.0 {
                    score += bm25_term(sub_tf, matched_count as f64);
                }
            } else {
                let mut matched_any_token = false;
                for st in sub_tokens {
                    let tok_tf = tokenize_lower(&entry.text_lower)
                        .filter(|w| *w == st)
                        .count() as f64;
                    if tok_tf > 0.0 {
                        matched_any_token = true;
                        let df = self.index.tokens.get(st).map_or(1, Vec::len).max(1) as f64;
                        score += bm25_term(tok_tf, df);
                    }
                }
                if !matched_any_token && sub_tf > 0.0 {
                    score += bm25_term(sub_tf, matched_count as f64);
                }
            }
        }

        for phrase_terms in &terms.phrases {
            let entry_toks: Vec<&str> = tokenize_lower(&entry.text_lower).collect();
            let mut phrase_tf = 0.0;
            for tok in phrase_terms {
                let tf = entry_toks.iter().filter(|w| **w == tok).count() as f64;
                if tf > 0.0 {
                    let df = self.index.tokens.get(tok).map_or(1, Vec::len).max(1) as f64;
                    score += bm25_term(tf, df);
                }
            }
            if entry_toks.len() >= phrase_terms.len() {
                for w in entry_toks.windows(phrase_terms.len()) {
                    if w.iter().zip(phrase_terms.iter()).all(|(a, b)| *a == b) {
                        phrase_tf += 1.0;
                    }
                }
            }
            if phrase_tf > 0.0 {
                // Exact phrase boost
                score += 1.5 * bm25_term(phrase_tf, matched_count as f64);
            }
        }

        for (prox_terms, max_dist) in &terms.proximities {
            let entry_toks: Vec<&str> = tokenize_lower(&entry.text_lower).collect();
            for tok in prox_terms {
                let tf = entry_toks.iter().filter(|w| **w == tok).count() as f64;
                if tf > 0.0 {
                    let df = self.index.tokens.get(tok).map_or(1, Vec::len).max(1) as f64;
                    score += bm25_term(tf, df);
                }
            }
            if let Some(min_span) = min_proximity_span_in_tokens(&entry_toks, prox_terms)
                && min_span <= *max_dist
            {
                // Closer proximity gets a strictly higher bonus
                let closeness = 1.0 / (1.0 + min_span as f64);
                score += 2.0 * closeness;
            }
        }

        for re in &terms.regexes {
            if re.is_match(&entry.text) {
                score += bm25_term(1.0, matched_count as f64);
            }
        }

        for (name, value) in &terms.field_equals {
            if entry.fields.iter().any(|(k, v)| k == name && v == value) {
                let df = self.index.fields.get(name).map_or(1, |entries| {
                    entries.iter().filter(|e| e.value == *value).count().max(1)
                }) as f64;
                let idf = (1.0 + (n_docs - df + 0.5) / (df + 0.5)).ln();
                score += 2.0 * idf;
            }
        }

        score
    }

    /// Alias for [`Self::run_query`].
    pub fn execute(&self, expr: &QueryExpr) -> QueryResult {
        self.run_query(expr)
    }

    fn compile(&self, expr: &QueryExpr) -> CompiledNode {
        let total = self.index.total_entries();
        let n = total.max(1) as f64;

        match expr {
            QueryExpr::TextContains(query) => {
                let lower = query.to_lowercase();
                if lower.is_empty() {
                    return CompiledNode {
                        plan: PlanNode {
                            strategy: AccessStrategy::EmptyResult,
                            predicate: "TextContains(\"\")".to_string(),
                            estimated_rows: 0,
                            selectivity: 0.0,
                            estimated_cost: 0.0,
                            children: Vec::new(),
                        },
                        expr: expr.clone(),
                        compiled_regex: None,
                        style_bitset: None,
                        children: Vec::new(),
                    };
                }
                let chars: Vec<char> = lower.chars().collect();
                if chars.len() >= 3 {
                    let trigrams = unique_trigrams(&chars);
                    let (est, cost) = self.estimate_trigram_cost(&trigrams, total);
                    CompiledNode {
                        plan: PlanNode {
                            strategy: AccessStrategy::TrigramIndexScan {
                                trigram_count: trigrams.len(),
                                query: query.clone(),
                            },
                            predicate: format!("TextContains({query:?})"),
                            estimated_rows: est,
                            selectivity: (est as f64 / n).min(1.0),
                            estimated_cost: cost,
                            children: Vec::new(),
                        },
                        expr: expr.clone(),
                        compiled_regex: None,
                        style_bitset: None,
                        children: Vec::new(),
                    }
                } else {
                    let est = ((n * 0.25).ceil() as usize).min(total);
                    let cost = 10.0 + n * 1.5;
                    CompiledNode {
                        plan: PlanNode {
                            strategy: AccessStrategy::LinearFallbackScan {
                                reason: "query < 3 chars (below trigram length)".to_string(),
                            },
                            predicate: format!("TextContains({query:?})"),
                            estimated_rows: est,
                            selectivity: if total == 0 { 0.0 } else { est as f64 / n },
                            estimated_cost: cost,
                            children: Vec::new(),
                        },
                        expr: expr.clone(),
                        compiled_regex: None,
                        style_bitset: None,
                        children: Vec::new(),
                    }
                }
            }
            QueryExpr::RegexMatch(pattern) => match BoundedRegex::compile(pattern) {
                Err(err) => CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::EmptyResult,
                        predicate: format!("RegexMatch({pattern:?} [invalid: {}])", err.message),
                        estimated_rows: 0,
                        selectivity: 0.0,
                        estimated_cost: 0.0,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                },
                Ok(re) => {
                    let anchors = re.required_literals().to_vec();
                    let mut all_trigrams = Vec::new();
                    let mut seen_tg = HashSet::new();
                    for anc in &anchors {
                        let chars: Vec<char> = anc.chars().collect();
                        for tg in unique_trigrams(&chars) {
                            if seen_tg.insert(tg.clone()) {
                                all_trigrams.push(tg);
                            }
                        }
                    }
                    if !all_trigrams.is_empty() {
                        let (est, base_cost) = self.estimate_trigram_cost(&all_trigrams, total);
                        let nfa_verify_cost = (est as f64) * 0.6;
                        CompiledNode {
                            plan: PlanNode {
                                strategy: AccessStrategy::RegexAnchorScan {
                                    anchors,
                                    trigram_count: all_trigrams.len(),
                                    pattern: pattern.clone(),
                                },
                                predicate: format!("RegexMatch({pattern:?})"),
                                estimated_rows: est,
                                selectivity: (est as f64 / n).min(1.0),
                                estimated_cost: base_cost + nfa_verify_cost,
                                children: Vec::new(),
                            },
                            expr: expr.clone(),
                            compiled_regex: Some(re),
                            style_bitset: None,
                            children: Vec::new(),
                        }
                    } else {
                        let est = ((n * 0.25).ceil() as usize).min(total);
                        let cost = 15.0 + n * 2.5;
                        CompiledNode {
                            plan: PlanNode {
                                strategy: AccessStrategy::LinearFallbackScan {
                                    reason: "regex has no >=3-char literal anchor".to_string(),
                                },
                                predicate: format!("RegexMatch({pattern:?})"),
                                estimated_rows: est,
                                selectivity: if total == 0 { 0.0 } else { est as f64 / n },
                                estimated_cost: cost,
                                children: Vec::new(),
                            },
                            expr: expr.clone(),
                            compiled_regex: Some(re),
                            style_bitset: None,
                            children: Vec::new(),
                        }
                    }
                }
            },
            QueryExpr::ExactToken(token) => {
                let norm = token.trim().to_lowercase();
                let count = if norm.is_empty() {
                    0
                } else {
                    self.index.tokens.get(&norm).map_or(0, Vec::len)
                };
                let cost = if count == 0 {
                    0.4
                } else {
                    1.0 + (count as f64) * 0.25
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::TokenIndexLookup { token: norm },
                        predicate: format!("ExactToken({token:?})"),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::PhraseMatch(terms) => {
                let (min_df, missing) = self.min_token_df(terms);
                let est = if missing || min_df == 0 {
                    0
                } else {
                    ((min_df as f64) * 0.5).ceil().max(1.0) as usize
                };
                let cost = if est == 0 {
                    0.5
                } else {
                    1.2 + (terms.len() as f64) * 0.25 + (min_df as f64) * 0.35
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::PhrasePositionalScan {
                            term_count: terms.len(),
                        },
                        predicate: format!("PhraseMatch({terms:?})"),
                        estimated_rows: est,
                        selectivity: (est as f64 / n).min(1.0),
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::Proximity {
                terms,
                max_distance,
            } => {
                let (min_df, missing) = self.min_token_df(terms);
                let est = if missing || min_df == 0 {
                    0
                } else {
                    ((min_df as f64) * 0.7).ceil().max(1.0) as usize
                };
                let cost = if est == 0 {
                    0.5
                } else {
                    1.3 + (terms.len() as f64) * 0.3 + (min_df as f64) * 0.4
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::ProximityPositionalScan {
                            term_count: terms.len(),
                            max_distance: *max_distance,
                        },
                        predicate: format!("Proximity({terms:?}, max_dist={max_distance})"),
                        estimated_rows: est,
                        selectivity: (est as f64 / n).min(1.0),
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::FieldEquals { name, value } => {
                let count = self.index.fields.get(name).map_or(0, |entries| {
                    entries.iter().filter(|e| e.value == *value).count()
                });
                let cost = if count == 0 {
                    0.3
                } else {
                    0.9 + (count as f64) * 0.2
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::FieldHashLookup {
                            name: name.clone(),
                            value: value.clone(),
                        },
                        predicate: format!("FieldEquals({name:?} == {value:?})"),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::InSection(sec) => {
                let (start_id, end_id) = self
                    .index
                    .section_ranges
                    .get(*sec)
                    .copied()
                    .unwrap_or((0, 0));
                let count = (end_id.saturating_sub(start_id)) as usize;
                let cost = if count == 0 {
                    0.2
                } else {
                    1.0 + (count as f64) * 0.2
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::SectionRangeScan {
                            section: *sec,
                            start_id,
                            end_id,
                        },
                        predicate: format!("InSection({sec})"),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::InTable => {
                let count = self.index.in_table_ids.len();
                let cost = if count == 0 {
                    0.2
                } else {
                    1.0 + (count as f64) * 0.2
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::BitsetMaskScan {
                            mask_name: "in_table".to_string(),
                        },
                        predicate: "InTable".to_string(),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::HasEquation => {
                let count = self.index.has_equation_ids.len();
                let cost = if count == 0 {
                    0.2
                } else {
                    1.0 + (count as f64) * 0.2
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::BitsetMaskScan {
                            mask_name: "has_equation".to_string(),
                        },
                        predicate: "HasEquation".to_string(),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::HasControl(kind) => {
                let count = self
                    .index
                    .style_index
                    .by_control
                    .get(kind)
                    .map_or(0, BitSet::count_ones);
                let cost = if count == 0 {
                    0.2
                } else {
                    0.8 + (count as f64) * 0.15
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::BitsetMaskScan {
                            mask_name: format!("control:{kind:?}"),
                        },
                        predicate: format!("HasControl({kind:?})"),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::StyleMatches(filter) => {
                // O(N/64) pre-evaluation via hardware POPCNT gives exact cardinality!
                let bs = self.index.style_index.eval_filter(
                    filter,
                    total,
                    &self.index.in_table,
                    &self.index.has_equation,
                );
                let count = bs.count_ones();
                let word_cost = (total.div_ceil(64) as f64) * 0.05;
                let cost = if count == 0 {
                    0.2 + word_cost
                } else {
                    0.7 + word_cost + (count as f64) * 0.15
                };
                let summary = filter.summary();
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::StyleBitmapScan {
                            filter_summary: summary.clone(),
                        },
                        predicate: format!("StyleMatches({summary})"),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: Some(bs),
                    children: Vec::new(),
                }
            }
            QueryExpr::OnPage(page) => {
                let count = self
                    .index
                    .spatial
                    .as_ref()
                    .and_then(|s| s.page_bitset(*page))
                    .map_or(0, BitSet::count_ones);
                let cost = if count == 0 {
                    0.2
                } else {
                    0.8 + (count as f64) * 0.15
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::SpatialIndexScan { page: *page },
                        predicate: format!("OnPage({page})"),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::WithinRect { page, x, y, w, h } => {
                let count = self
                    .index
                    .spatial
                    .as_ref()
                    .map_or(0, |s| s.query_entry_ids(*page, *x, *y, *w, *h).len());
                let cost = if count == 0 {
                    0.3
                } else {
                    0.9 + (count as f64) * 0.2
                };
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::SpatialIndexScan { page: *page },
                        predicate: format!(
                            "WithinRect(page={page}, x={x:.1}, y={y:.1}, w={w:.1}, h={h:.1})"
                        ),
                        estimated_rows: count,
                        selectivity: count as f64 / n,
                        estimated_cost: cost,
                        children: Vec::new(),
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: Vec::new(),
                }
            }
            QueryExpr::And(parts) => {
                if parts.is_empty() {
                    return CompiledNode {
                        plan: PlanNode {
                            strategy: AccessStrategy::AllEntries,
                            predicate: "And()".to_string(),
                            estimated_rows: total,
                            selectivity: if total == 0 { 0.0 } else { 1.0 },
                            estimated_cost: total as f64 * 0.2,
                            children: Vec::new(),
                        },
                        expr: expr.clone(),
                        compiled_regex: None,
                        style_bitset: None,
                        children: Vec::new(),
                    };
                }
                let mut compiled_children: Vec<CompiledNode> =
                    parts.iter().map(|p| self.compile(p)).collect();
                // Cost-based predicate pushdown: order branches by ascending estimated cost,
                // tie-breaking by ascending estimated cardinality.
                compiled_children.sort_by(|a, b| {
                    a.plan
                        .estimated_cost
                        .total_cmp(&b.plan.estimated_cost)
                        .then_with(|| a.plan.estimated_rows.cmp(&b.plan.estimated_rows))
                });

                let mut combined_sel = 1.0_f64;
                let mut min_est = total;
                let mut running_rows = compiled_children[0].plan.estimated_rows as f64;
                let mut total_cost = compiled_children[0].plan.estimated_cost;
                for (i, ch) in compiled_children.iter().enumerate() {
                    combined_sel *= ch.plan.selectivity;
                    min_est = min_est.min(ch.plan.estimated_rows);
                    if i > 0 {
                        let probe_cost = match ch.plan.strategy {
                            AccessStrategy::LinearFallbackScan { .. }
                            | AccessStrategy::Complement => running_rows * 0.9,
                            _ => {
                                let rhs = ch.plan.estimated_rows.max(1) as f64;
                                running_rows.min(rhs) * (rhs.max(2.0).log2() * 0.15)
                            }
                        };
                        total_cost += probe_cost;
                        running_rows *= ch.plan.selectivity;
                    }
                }
                let est = if min_est == 0 {
                    0
                } else {
                    ((n * combined_sel).round() as usize).min(min_est)
                };
                let child_plans: Vec<PlanNode> =
                    compiled_children.iter().map(|c| c.plan.clone()).collect();
                let ordered_exprs: Vec<QueryExpr> =
                    compiled_children.iter().map(|c| c.expr.clone()).collect();
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::GallopingIntersect,
                        predicate: format!("And({} predicates)", ordered_exprs.len()),
                        estimated_rows: est,
                        selectivity: combined_sel,
                        estimated_cost: total_cost,
                        children: child_plans,
                    },
                    expr: QueryExpr::And(ordered_exprs),
                    compiled_regex: None,
                    style_bitset: None,
                    children: compiled_children,
                }
            }
            QueryExpr::Or(parts) => {
                if parts.is_empty() {
                    return CompiledNode {
                        plan: PlanNode {
                            strategy: AccessStrategy::EmptyResult,
                            predicate: "Empty".to_string(),
                            estimated_rows: 0,
                            selectivity: 0.0,
                            estimated_cost: 0.0,
                            children: Vec::new(),
                        },
                        expr: expr.clone(),
                        compiled_regex: None,
                        style_bitset: None,
                        children: Vec::new(),
                    };
                }
                let compiled_children: Vec<CompiledNode> =
                    parts.iter().map(|p| self.compile(p)).collect();
                let mut complement_sel = 1.0_f64;
                let mut max_est = 0usize;
                let mut sum_cost = 0.0_f64;
                for ch in &compiled_children {
                    complement_sel *= 1.0 - ch.plan.selectivity;
                    max_est = max_est.max(ch.plan.estimated_rows);
                    sum_cost += ch.plan.estimated_cost;
                }
                let combined_sel = (1.0 - complement_sel).clamp(0.0, 1.0);
                let est = ((n * combined_sel).round() as usize).clamp(max_est, total);
                let child_plans: Vec<PlanNode> =
                    compiled_children.iter().map(|c| c.plan.clone()).collect();
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::SortedUnion,
                        predicate: format!("Or({} predicates)", parts.len()),
                        estimated_rows: est,
                        selectivity: combined_sel,
                        estimated_cost: sum_cost + (est as f64) * 0.2,
                        children: child_plans,
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: compiled_children,
                }
            }
            QueryExpr::Not(inner) => {
                let child = self.compile(inner);
                let est = total.saturating_sub(child.plan.estimated_rows);
                let sel = (1.0 - child.plan.selectivity).clamp(0.0, 1.0);
                let cost = child.plan.estimated_cost + n * 0.35;
                let child_plan = child.plan.clone();
                CompiledNode {
                    plan: PlanNode {
                        strategy: AccessStrategy::Complement,
                        predicate: format!("Not({})", child_plan.predicate),
                        estimated_rows: est,
                        selectivity: sel,
                        estimated_cost: cost,
                        children: vec![child_plan],
                    },
                    expr: expr.clone(),
                    compiled_regex: None,
                    style_bitset: None,
                    children: vec![child],
                }
            }
        }
    }

    fn estimate_trigram_cost(&self, trigrams: &[String], _total: usize) -> (usize, f64) {
        let mut min_list = usize::MAX;
        let mut missing = false;
        for tg in trigrams {
            match self.index.trigrams.get(tg) {
                Some(list) if !list.is_empty() => {
                    min_list = min_list.min(list.len());
                }
                _ => {
                    missing = true;
                    break;
                }
            }
        }
        if missing || min_list == usize::MAX {
            (0, 0.5)
        } else {
            let decay = 0.75_f64.powi((trigrams.len().saturating_sub(1)).min(4) as i32);
            let est = ((min_list as f64 * decay).ceil() as usize).clamp(1, min_list);
            let cost = 1.2
                + (trigrams.len().min(8) as f64) * 0.15
                + (min_list as f64) * 0.45
                + (est as f64) * 0.35;
            (est, cost)
        }
    }

    fn min_token_df(&self, terms: &[String]) -> (usize, bool) {
        if terms.is_empty() {
            return (0, true);
        }
        let mut min_df = usize::MAX;
        for t in terms {
            match self.index.tokens.get(t) {
                Some(list) if !list.is_empty() => min_df = min_df.min(list.len()),
                _ => return (0, true),
            }
        }
        if min_df == usize::MAX {
            (0, true)
        } else {
            (min_df, false)
        }
    }

    /// Intersects all trigrams using word-aligned `BitSet` postings when available,
    /// falling back cleanly to sorted `Vec<u32>` galloping intersection.
    fn trigram_candidates(&self, trigrams: &[String]) -> Vec<u32> {
        if trigrams.is_empty() {
            return Vec::new();
        }
        // Prefer O(N/64) BitSet postings intersection when populated
        if !self.index.trigram_bitsets.is_empty() {
            let mut masks: Vec<(&BitSet, usize)> = Vec::with_capacity(trigrams.len());
            for tg in trigrams {
                match (
                    self.index.trigram_bitsets.get(tg),
                    self.index.trigrams.get(tg),
                ) {
                    (Some(bs), Some(list)) if !list.is_empty() => masks.push((bs, list.len())),
                    _ => return Vec::new(),
                }
            }
            masks.sort_by_key(|(_, len)| *len);
            let mut acc = masks[0].0.clone();
            for &(bs, _) in &masks[1..] {
                acc.and_inplace(bs);
                if acc.is_all_zero() {
                    return Vec::new();
                }
            }
            return acc.to_sorted_ids();
        }

        let mut lists: Vec<&[u32]> = Vec::with_capacity(trigrams.len());
        for tg in trigrams {
            match self.index.trigrams.get(tg) {
                Some(list) if !list.is_empty() => lists.push(list.as_slice()),
                _ => return Vec::new(),
            }
        }
        lists.sort_by_key(|l| l.len());
        let mut candidates = lists[0].to_vec();
        for list in &lists[1..] {
            if candidates.is_empty() {
                return Vec::new();
            }
            candidates = intersect_sorted(&candidates, list);
        }
        candidates
    }

    fn bitset_for_node<'b>(&'b self, node: &'b CompiledNode) -> Option<&'b BitSet> {
        if let Some(ref bs) = node.style_bitset {
            return Some(bs);
        }
        match &node.expr {
            QueryExpr::InTable => Some(&self.index.in_table),
            QueryExpr::HasEquation => Some(&self.index.has_equation),
            QueryExpr::HasControl(kind) => self.index.style_index.by_control.get(kind),
            QueryExpr::OnPage(page) => self
                .index
                .spatial
                .as_ref()
                .and_then(|s| s.page_bitset(*page)),
            _ => None,
        }
    }

    fn eval_compiled_with_explain(&self, node: &CompiledNode) -> (Vec<u32>, ExplainNode) {
        let mut child_explains = Vec::with_capacity(node.children.len());
        let mut index_hits = usize::from(!matches!(
            node.plan.strategy,
            AccessStrategy::LinearFallbackScan { .. }
                | AccessStrategy::AllEntries
                | AccessStrategy::EmptyResult
                | AccessStrategy::GallopingIntersect
                | AccessStrategy::SortedUnion
                | AccessStrategy::Complement
        ));

        for ch in &node.children {
            let (_, ce) = self.eval_compiled_with_explain(ch);
            index_hits += ce.index_hits;
            child_explains.push(ce);
        }
        let ids = self.eval_compiled(node);
        let explain_node = ExplainNode {
            operator: node.plan.strategy.label(),
            strategy: node.plan.strategy.clone(),
            predicate: node.plan.predicate.clone(),
            estimated_rows: node.plan.estimated_rows,
            actual_rows: Some(ids.len()),
            selectivity: node.plan.selectivity,
            estimated_cost: node.plan.estimated_cost,
            index_hits,
            children: child_explains,
        };
        (ids, explain_node)
    }

    fn eval_compiled(&self, node: &CompiledNode) -> Vec<u32> {
        match &node.expr {
            QueryExpr::TextContains(query) => {
                let lower = query.to_lowercase();
                if lower.is_empty() {
                    return Vec::new();
                }
                let chars: Vec<char> = lower.chars().collect();
                if chars.len() >= 3 {
                    let trigrams = unique_trigrams(&chars);
                    let mut candidates = self.trigram_candidates(&trigrams);
                    candidates.retain(|&id| {
                        self.index
                            .entries
                            .get(id as usize)
                            .is_some_and(|e| e.text_lower.contains(&lower))
                    });
                    candidates
                } else {
                    self.index
                        .entries
                        .iter()
                        .filter(|e| e.text_lower.contains(&lower))
                        .map(|e| e.id)
                        .collect()
                }
            }
            QueryExpr::RegexMatch(pattern) => {
                let owned_re;
                let re = match &node.compiled_regex {
                    Some(r) => r,
                    None => match BoundedRegex::compile(pattern) {
                        Ok(r) => {
                            owned_re = r;
                            &owned_re
                        }
                        Err(_) => return Vec::new(),
                    },
                };
                // Extract trigrams from all required literal anchors
                let mut trigrams = Vec::new();
                let mut seen = HashSet::new();
                for anc in re.required_literals() {
                    let chars: Vec<char> = anc.chars().collect();
                    for tg in unique_trigrams(&chars) {
                        if seen.insert(tg.clone()) {
                            trigrams.push(tg);
                        }
                    }
                }
                if !trigrams.is_empty() {
                    let mut candidates = self.trigram_candidates(&trigrams);
                    candidates.retain(|&id| {
                        self.index
                            .entries
                            .get(id as usize)
                            .is_some_and(|e| re.is_match(&e.text))
                    });
                    candidates
                } else {
                    self.index
                        .entries
                        .iter()
                        .filter(|e| re.is_match(&e.text))
                        .map(|e| e.id)
                        .collect()
                }
            }
            QueryExpr::ExactToken(token) => {
                let norm = token.trim().to_lowercase();
                if norm.is_empty() {
                    return Vec::new();
                }
                self.index.tokens.get(&norm).cloned().unwrap_or_default()
            }
            QueryExpr::PhraseMatch(terms) => self.eval_phrase(terms),
            QueryExpr::Proximity {
                terms,
                max_distance,
            } => self.eval_proximity(terms, *max_distance),
            QueryExpr::FieldEquals { name, value } => {
                let mut ids: Vec<u32> = self
                    .index
                    .fields
                    .get(name)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter(|e| e.value == *value)
                            .map(|e| e.entry_id)
                            .collect()
                    })
                    .unwrap_or_default();
                ids.sort_unstable();
                ids.dedup();
                ids
            }
            QueryExpr::InSection(sec) => {
                let Some(&(start, end)) = self.index.section_ranges.get(*sec) else {
                    return Vec::new();
                };
                (start..end).collect()
            }
            QueryExpr::InTable => self.index.in_table_ids.clone(),
            QueryExpr::HasEquation => self.index.has_equation_ids.clone(),
            QueryExpr::HasControl(kind) => self
                .index
                .style_index
                .by_control
                .get(kind)
                .map(BitSet::to_sorted_ids)
                .unwrap_or_default(),
            QueryExpr::StyleMatches(filter) => {
                if let Some(ref bs) = node.style_bitset {
                    bs.to_sorted_ids()
                } else {
                    self.index
                        .style_index
                        .eval_filter(
                            filter,
                            self.index.entries.len(),
                            &self.index.in_table,
                            &self.index.has_equation,
                        )
                        .to_sorted_ids()
                }
            }
            QueryExpr::OnPage(page) => self
                .index
                .spatial
                .as_ref()
                .map(|s| s.entry_ids_on_page(*page))
                .unwrap_or_default(),
            QueryExpr::WithinRect { page, x, y, w, h } => self
                .index
                .spatial
                .as_ref()
                .map(|s| s.query_entry_ids(*page, *x, *y, *w, *h))
                .unwrap_or_default(),
            QueryExpr::And(_) => {
                if node.children.is_empty() {
                    return (0..self.index.entries.len() as u32).collect();
                }
                // Word-aligned BitSet fast path when multiple children are pure BitSet masks
                // (including StyleMatches, InTable, HasEquation, HasControl, OnPage, and negated masks)
                let mut bitset_acc: Option<BitSet> = None;
                let mut remaining: Vec<&CompiledNode> = Vec::with_capacity(node.children.len());
                for ch in &node.children {
                    if let Some(bs) = self.bitset_for_node(ch) {
                        match &mut bitset_acc {
                            Some(acc) => acc.and_inplace(bs),
                            None => bitset_acc = Some(bs.clone()),
                        }
                    } else if let QueryExpr::Not(_) = &ch.expr
                        && let Some(inner_ch) = ch.children.first()
                        && let Some(neg_bs) = self.bitset_for_node(inner_ch)
                        && let Some(acc) = &mut bitset_acc
                    {
                        acc.andnot_inplace(neg_bs);
                    } else {
                        remaining.push(ch);
                    }
                }

                if remaining.is_empty() {
                    return bitset_acc.map(|b| b.to_sorted_ids()).unwrap_or_default();
                }

                let mut acc = if let Some(ref bs) = bitset_acc {
                    if bs.is_all_zero() {
                        return Vec::new();
                    }
                    if bs.count_ones() <= remaining[0].plan.estimated_rows {
                        let mut acc = bs.to_sorted_ids();
                        for ch in remaining {
                            if acc.is_empty() {
                                break;
                            }
                            let use_residual = matches!(
                                ch.plan.strategy,
                                AccessStrategy::LinearFallbackScan { .. }
                                    | AccessStrategy::Complement
                            ) || acc.len() <= 16;
                            if use_residual && !expr_needs_spatial(&ch.expr) {
                                acc.retain(|&id| {
                                    self.index
                                        .entries
                                        .get(id as usize)
                                        .is_some_and(|e| matches_indexed_entry(e, &ch.expr))
                                });
                            } else {
                                let rhs = self.eval_compiled(ch);
                                acc = intersect_sorted(&acc, &rhs);
                            }
                        }
                        return acc;
                    }
                    self.eval_compiled(remaining[0])
                } else {
                    self.eval_compiled(remaining[0])
                };

                if let Some(ref bs) = bitset_acc {
                    acc.retain(|&id| bs.contains(id as usize));
                }

                for ch in &remaining[1..] {
                    if acc.is_empty() {
                        break;
                    }
                    let use_residual = matches!(
                        ch.plan.strategy,
                        AccessStrategy::LinearFallbackScan { .. } | AccessStrategy::Complement
                    ) || acc.len() <= 16;
                    if use_residual && !expr_needs_spatial(&ch.expr) {
                        acc.retain(|&id| {
                            self.index
                                .entries
                                .get(id as usize)
                                .is_some_and(|e| matches_indexed_entry(e, &ch.expr))
                        });
                    } else {
                        let rhs = self.eval_compiled(ch);
                        acc = intersect_sorted(&acc, &rhs);
                    }
                }
                acc
            }
            QueryExpr::Or(_) => {
                if node.children.is_empty() {
                    return Vec::new();
                }
                if node
                    .children
                    .iter()
                    .all(|ch| self.bitset_for_node(ch).is_some())
                {
                    let mut bs = BitSet::with_len(self.index.entries.len());
                    for ch in &node.children {
                        if let Some(rhs) = self.bitset_for_node(ch) {
                            bs.or_inplace(rhs);
                        }
                    }
                    return bs.to_sorted_ids();
                }
                let mut acc: Vec<u32> = Vec::new();
                for ch in &node.children {
                    let rhs = self.eval_compiled(ch);
                    acc = union_sorted(&acc, &rhs);
                }
                acc
            }
            QueryExpr::Not(_) => {
                let excluded = if let Some(ch) = node.children.first() {
                    self.eval_compiled(ch)
                } else {
                    Vec::new()
                };
                complement_sorted(self.index.entries.len() as u32, &excluded)
            }
        }
    }

    fn eval_phrase(&self, terms: &[String]) -> Vec<u32> {
        if terms.is_empty() {
            return Vec::new();
        }
        let mut lists: Vec<&[u32]> = Vec::with_capacity(terms.len());
        for t in terms {
            match self.index.tokens.get(t) {
                Some(l) if !l.is_empty() => lists.push(l.as_slice()),
                _ => return Vec::new(),
            }
        }
        lists.sort_by_key(|l| l.len());
        let mut candidates = lists[0].to_vec();
        for l in &lists[1..] {
            if candidates.is_empty() {
                return Vec::new();
            }
            candidates = intersect_sorted(&candidates, l);
        }
        if terms.len() == 1 {
            return candidates;
        }
        candidates.retain(|&eid| self.entry_matches_phrase_positional(eid, terms));
        candidates
    }

    fn entry_matches_phrase_positional(&self, entry_id: u32, terms: &[String]) -> bool {
        let mut pos_lists: Vec<&[u32]> = Vec::with_capacity(terms.len());
        for t in terms {
            let Some(entries) = self.index.token_positions.get(t) else {
                return false;
            };
            let Ok(idx) = entries.binary_search_by_key(&entry_id, |(id, _)| *id) else {
                return false;
            };
            pos_lists.push(&entries[idx].1);
        }
        for &start_pos in pos_lists[0] {
            let mut ok = true;
            for (offset, plist) in pos_lists.iter().enumerate().skip(1) {
                let target = start_pos.saturating_add(offset as u32);
                if plist.binary_search(&target).is_err() {
                    ok = false;
                    break;
                }
            }
            if ok {
                return true;
            }
        }
        false
    }

    fn eval_proximity(&self, terms: &[String], max_distance: usize) -> Vec<u32> {
        if terms.is_empty() {
            return Vec::new();
        }
        let mut lists: Vec<&[u32]> = Vec::with_capacity(terms.len());
        for t in terms {
            match self.index.tokens.get(t) {
                Some(l) if !l.is_empty() => lists.push(l.as_slice()),
                _ => return Vec::new(),
            }
        }
        lists.sort_by_key(|l| l.len());
        let mut candidates = lists[0].to_vec();
        for l in &lists[1..] {
            if candidates.is_empty() {
                return Vec::new();
            }
            candidates = intersect_sorted(&candidates, l);
        }
        if terms.len() == 1 {
            return candidates;
        }
        candidates.retain(|&eid| self.entry_matches_proximity_positional(eid, terms, max_distance));
        candidates
    }

    fn entry_matches_proximity_positional(
        &self,
        entry_id: u32,
        terms: &[String],
        max_distance: usize,
    ) -> bool {
        let mut pos_lists: Vec<&[u32]> = Vec::with_capacity(terms.len());
        for t in terms {
            let Some(entries) = self.index.token_positions.get(t) else {
                return false;
            };
            let Ok(idx) = entries.binary_search_by_key(&entry_id, |(id, _)| *id) else {
                return false;
            };
            if entries[idx].1.is_empty() {
                return false;
            }
            pos_lists.push(&entries[idx].1);
        }
        min_span_across_sorted_lists(&pos_lists).is_some_and(|span| span <= max_distance)
    }
}

fn expr_needs_spatial(expr: &QueryExpr) -> bool {
    match expr {
        QueryExpr::OnPage(_) | QueryExpr::WithinRect { .. } => true,
        QueryExpr::And(parts) | QueryExpr::Or(parts) => parts.iter().any(expr_needs_spatial),
        QueryExpr::Not(inner) => expr_needs_spatial(inner),
        _ => false,
    }
}

/// Computes the minimum span `max_pos - min_pos` selecting one position from each sorted list.
fn min_span_across_sorted_lists(lists: &[&[u32]]) -> Option<usize> {
    if lists.is_empty() || lists.iter().any(|l| l.is_empty()) {
        return None;
    }
    let mut ptrs = vec![0usize; lists.len()];
    let mut best = usize::MAX;
    loop {
        let mut min_val = u32::MAX;
        let mut max_val = 0u32;
        let mut min_list_idx = 0usize;
        for (i, list) in lists.iter().enumerate() {
            let v = list[ptrs[i]];
            if v < min_val {
                min_val = v;
                min_list_idx = i;
            }
            if v > max_val {
                max_val = v;
            }
        }
        best = best.min((max_val - min_val) as usize);
        if best == 0 {
            return Some(0);
        }
        ptrs[min_list_idx] += 1;
        if ptrs[min_list_idx] >= lists[min_list_idx].len() {
            break;
        }
    }
    Some(best)
}

fn min_proximity_span_in_tokens(tokens: &[&str], terms: &[String]) -> Option<usize> {
    if terms.is_empty() {
        return None;
    }
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); terms.len()];
    for (pos, &tok) in tokens.iter().enumerate() {
        for (ti, term) in terms.iter().enumerate() {
            if tok == term {
                lists[ti].push(pos as u32);
            }
        }
    }
    let slices: Vec<&[u32]> = lists.iter().map(Vec::as_slice).collect();
    min_span_across_sorted_lists(&slices)
}

// ============================================================================
// 12. Linear-Scan Reference Oracle & Helper Functions
// ============================================================================

/// Evaluates `expr` directly via unindexed linear scan over `doc`.
/// Useful as a reference oracle for correctness verification and cold-vs-indexed benchmarking.
pub fn run_linear_scan(doc: &Document, expr: &QueryExpr) -> Vec<SearchHit> {
    run_linear_scan_with_spatial(doc, expr, None)
}

/// Evaluates `expr` via unindexed linear scan over `doc`, optionally resolving spatial predicates
/// against `spatial`.
pub fn run_linear_scan_with_spatial(
    doc: &Document,
    expr: &QueryExpr,
    spatial: Option<&SpatialIndex>,
) -> Vec<SearchHit> {
    let needle_hint = extract_primary_needle(expr);
    let mut terms = ScoringTerms::default();
    extract_scoring_terms(expr, &mut terms);
    let mut hits = Vec::new();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let text = p.plain_text();
            let text_lower = text.to_lowercase();
            let location = format!("s{s_idx}:pi={p_idx}");
            let mut para_fields = Vec::new();
            collect_direct_fields(p, &mut para_fields);
            let (style, controls, has_fn, has_pic) = extract_para_style_and_controls(doc, p);
            let entry = IndexedEntry {
                id: 0,
                section: s_idx,
                paragraph: p_idx,
                table_cell: None,
                location,
                text,
                text_lower,
                in_table: false,
                has_table: p.tables().next().is_some(),
                has_equation: para_has_direct_equation(p),
                fields: para_fields,
                has_footnote: has_fn,
                has_picture: has_pic,
                style,
                controls,
            };
            if matches_indexed_entry_with_spatial(&entry, expr, spatial) {
                hits.push(entry_to_search_hit(
                    &entry,
                    needle_hint.as_deref(),
                    &terms.regexes,
                ));
            }

            for (t_idx, tbl) in p.tables().enumerate() {
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        let ctext = cell.plain_text();
                        let ctext_lower = ctext.to_lowercase();
                        let cloc = format!("s{s_idx}:pi={p_idx}:tbl={t_idx}:r{r_idx}c{c_idx}");
                        let mut cell_fields = Vec::new();
                        for cp in &cell.paragraphs {
                            collect_direct_fields(cp, &mut cell_fields);
                        }
                        let (cstyle, ccontrols, c_fn, c_pic) =
                            extract_paragraphs_style_and_controls(doc, &cell.paragraphs);
                        let cell_entry = IndexedEntry {
                            id: 0,
                            section: s_idx,
                            paragraph: p_idx,
                            table_cell: Some((t_idx, r_idx, c_idx)),
                            location: cloc,
                            text: ctext,
                            text_lower: ctext_lower,
                            in_table: true,
                            has_table: true,
                            has_equation: cell.paragraphs.iter().any(para_has_direct_equation),
                            fields: cell_fields,
                            has_footnote: c_fn,
                            has_picture: c_pic,
                            style: cstyle,
                            controls: ccontrols,
                        };
                        if matches_indexed_entry_with_spatial(&cell_entry, expr, spatial) {
                            hits.push(entry_to_search_hit(
                                &cell_entry,
                                needle_hint.as_deref(),
                                &terms.regexes,
                            ));
                        }
                    }
                }
            }
        }
    }

    hits
}

fn matches_style_filter_entry(entry: &IndexedEntry, f: &StyleFilter) -> bool {
    if f.is_contradictory() {
        return false;
    }
    if let Some(v) = f.bold
        && entry.style.bold != v
    {
        return false;
    }
    if let Some(v) = f.italic
        && entry.style.italic != v
    {
        return false;
    }
    if let Some(v) = f.underline
        && entry.style.underline != v
    {
        return false;
    }
    if let Some(v) = f.strikeout
        && entry.style.strikeout != v
    {
        return false;
    }
    if let Some(v) = f.in_table
        && entry.in_table != v
    {
        return false;
    }
    if let Some(v) = f.has_footnote
        && entry.has_footnote != v
    {
        return false;
    }
    if let Some(v) = f.has_equation
        && entry.has_equation != v
    {
        return false;
    }
    if let Some(v) = f.has_picture
        && entry.has_picture != v
    {
        return false;
    }
    if let Some(ref font) = f.font_name {
        let needle = font.trim().to_lowercase();
        if needle.is_empty()
            || !entry
                .style
                .font_names
                .iter()
                .any(|fnm| fnm.contains(&needle))
        {
            return false;
        }
    }
    if let Some((min_pt, max_pt)) = f.font_size_range_pt {
        let lo = pt_to_tenths(min_pt);
        let hi = pt_to_tenths(max_pt);
        if !entry
            .style
            .font_sizes_tenths_pt
            .iter()
            .any(|&sz| sz >= lo && sz <= hi)
        {
            return false;
        }
    }
    if let Some(color) = f.text_color {
        let rgb = color_to_rgb_u32(color);
        if !entry.style.text_colors.contains(&rgb) {
            return false;
        }
    }
    if let Some(align) = f.alignment
        && !entry.style.alignments.contains(&align)
    {
        return false;
    }
    if let Some(lvl) = f.heading_level
        && !entry.style.heading_levels.contains(&lvl)
    {
        return false;
    }
    if let Some(sid) = f.style_id
        && !entry.style.style_ids.contains(&sid)
    {
        return false;
    }
    true
}

fn matches_indexed_entry(entry: &IndexedEntry, expr: &QueryExpr) -> bool {
    matches_indexed_entry_with_spatial(entry, expr, None)
}

fn matches_indexed_entry_with_spatial(
    entry: &IndexedEntry,
    expr: &QueryExpr,
    spatial: Option<&SpatialIndex>,
) -> bool {
    match expr {
        QueryExpr::TextContains(q) => {
            let lower = q.to_lowercase();
            !lower.is_empty() && entry.text_lower.contains(&lower)
        }
        QueryExpr::ExactToken(tok) => {
            let norm = tok.trim().to_lowercase();
            !norm.is_empty() && tokenize_lower(&entry.text_lower).any(|w| w == norm)
        }
        QueryExpr::RegexMatch(pat) => BoundedRegex::compile(pat)
            .map(|re| re.is_match(&entry.text))
            .unwrap_or(false),
        QueryExpr::PhraseMatch(terms) => {
            let norm: Vec<String> = terms
                .iter()
                .flat_map(|t| {
                    tokenize_lower(&t.to_lowercase())
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .collect();
            if norm.is_empty() {
                return false;
            }
            let toks: Vec<&str> = tokenize_lower(&entry.text_lower).collect();
            toks.windows(norm.len())
                .any(|w| w.iter().zip(norm.iter()).all(|(a, b)| *a == b))
        }
        QueryExpr::Proximity {
            terms,
            max_distance,
        } => {
            let norm: Vec<String> = terms
                .iter()
                .flat_map(|t| {
                    tokenize_lower(&t.to_lowercase())
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .collect();
            if norm.is_empty() {
                return false;
            }
            let toks: Vec<&str> = tokenize_lower(&entry.text_lower).collect();
            min_proximity_span_in_tokens(&toks, &norm).is_some_and(|span| span <= *max_distance)
        }
        QueryExpr::FieldEquals { name, value } => {
            entry.fields.iter().any(|(k, v)| k == name && v == value)
        }
        QueryExpr::InSection(sec) => entry.section == *sec,
        QueryExpr::InTable => entry.in_table,
        QueryExpr::HasEquation => entry.has_equation,
        QueryExpr::HasControl(kind) => entry.controls.contains(kind),
        QueryExpr::StyleMatches(filter) => matches_style_filter_entry(entry, filter),
        QueryExpr::OnPage(page) => {
            if entry.table_cell.is_some() {
                return false;
            }
            spatial.is_some_and(|sp| {
                sp.boxes().iter().any(|b| {
                    b.page == *page && b.section == entry.section && b.paragraph == entry.paragraph
                })
            })
        }
        QueryExpr::WithinRect { page, x, y, w, h } => {
            if entry.table_cell.is_some() {
                return false;
            }
            spatial.is_some_and(|sp| {
                sp.query_rect(*page, *x, *y, *w, *h)
                    .iter()
                    .any(|b| b.section == entry.section && b.paragraph == entry.paragraph)
            })
        }
        QueryExpr::And(parts) => parts
            .iter()
            .all(|p| matches_indexed_entry_with_spatial(entry, p, spatial)),
        QueryExpr::Or(parts) => parts
            .iter()
            .any(|p| matches_indexed_entry_with_spatial(entry, p, spatial)),
        QueryExpr::Not(inner) => !matches_indexed_entry_with_spatial(entry, inner, spatial),
    }
}

fn extract_primary_needle(expr: &QueryExpr) -> Option<String> {
    match expr {
        QueryExpr::TextContains(s) if !s.is_empty() => Some(s.to_lowercase()),
        QueryExpr::ExactToken(s) if !s.trim().is_empty() => Some(s.trim().to_lowercase()),
        QueryExpr::PhraseMatch(terms) => terms.first().map(|t| t.to_lowercase()),
        QueryExpr::Proximity { terms, .. } => terms.first().map(|t| t.to_lowercase()),
        QueryExpr::FieldEquals { value, .. } if !value.is_empty() => Some(value.to_lowercase()),
        QueryExpr::And(parts) | QueryExpr::Or(parts) => {
            parts.iter().find_map(extract_primary_needle)
        }
        _ => None,
    }
}

fn entry_to_search_hit(
    entry: &IndexedEntry,
    needle_lower: Option<&str>,
    regexes: &[BoundedRegex],
) -> SearchHit {
    let char_offset = needle_lower
        .and_then(|n| {
            entry
                .text_lower
                .find(n)
                .map(|byte_pos| entry.text_lower[..byte_pos].chars().count())
        })
        .or_else(|| {
            regexes
                .iter()
                .find_map(|re| re.find(&entry.text).map(|(start, _)| start))
        })
        .unwrap_or(0);
    SearchHit {
        section: entry.section,
        paragraph: entry.paragraph,
        location: entry.location.clone(),
        table_cell: entry.table_cell,
        char_offset,
        snippet: entry.text.clone(),
    }
}

fn unique_trigrams(chars: &[char]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for w in chars.windows(3) {
        let mut s = String::with_capacity(12);
        s.push(w[0]);
        s.push(w[1]);
        s.push(w[2]);
        if seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

/// Intersects two strictly ascending sorted `u32` posting slices using adaptive galloping
/// search (when sizes are skewed >= 4x) or two-pointer linear merge (when balanced).
pub fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };

    if large.len() >= small.len().saturating_mul(4) {
        let mut out = Vec::with_capacity(small.len());
        let mut lo = 0usize;
        for &target in small {
            if lo >= large.len() {
                break;
            }
            match large[lo].cmp(&target) {
                Ordering::Equal => {
                    out.push(target);
                    lo += 1;
                    continue;
                }
                Ordering::Greater => continue,
                Ordering::Less => {}
            }
            let mut step = 1usize;
            let mut hi = lo + step;
            while hi < large.len() && large[hi] < target {
                lo = hi;
                step <<= 1;
                hi = lo.saturating_add(step);
            }
            let bound = hi.min(large.len());
            match large[lo..bound].binary_search(&target) {
                Ok(rel) => {
                    out.push(target);
                    lo = lo + rel + 1;
                }
                Err(rel) => {
                    lo += rel;
                }
            }
        }
        out
    } else {
        let mut out = Vec::with_capacity(small.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < small.len() && j < large.len() {
            match small[i].cmp(&large[j]) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    out.push(small[i]);
                    i += 1;
                    j += 1;
                }
            }
        }
        out
    }
}

/// Computes the sorted ascending union of two sorted `u32` posting slices.
pub fn union_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

/// Computes the complement of sorted `excluded` within `0..universe`.
pub fn complement_sorted(universe: u32, excluded: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity((universe as usize).saturating_sub(excluded.len()));
    let mut ex_idx = 0usize;
    for id in 0..universe {
        while ex_idx < excluded.len() && excluded[ex_idx] < id {
            ex_idx += 1;
        }
        if ex_idx < excluded.len() && excluded[ex_idx] == id {
            ex_idx += 1;
        } else {
            out.push(id);
        }
    }
    out
}

// ============================================================================
// 13. Comprehensive Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_core::builder::DocumentBuilder;
    use crate::model::{
        CharShape, FontFace, FootnoteObject, ParaShape, PictureObject, Run, TextWrapMode,
    };
    use crate::paint::LogicalPos;
    use crate::units::HwpUnit;

    fn build_synthetic_stress_doc() -> Document {
        let mut b = DocumentBuilder::new()
            .title("Query Optimizer Stress Document")
            .author("query-dx")
            .heading(1, "Overview Report")
            .field("department", "Platform")
            .field("status", "Approved");

        for i in 0..120 {
            b = b.paragraph(format!(
                "Paragraph {i}: standard corporate body content discussing quarterly metrics and architecture."
            ));
        }
        b = b
            .table_from_rows(
                ["Item", "Department", "Amount"],
                [
                    ["Quantum Engine License", "Platform", "500000"],
                    ["Support Contract", "Security", "250000"],
                ],
            )
            .equation("E = m c^2 + sqrt{alpha}")
            .new_section()
            .heading(1, "Appendix Section")
            .paragraph("Quantum mechanics appendix note with rare keyword zephyr.")
            .equation("int_0^1 x^2 dx");

        b.build()
    }

    #[test]
    fn galloping_and_merge_intersection_match_naive() {
        let small: Vec<u32> = vec![1, 5, 42, 100, 999];
        let large: Vec<u32> = (0..1000).step_by(3).collect();
        let got = intersect_sorted(&small, &large);
        assert_eq!(got, vec![42, 999]);

        let balanced_a = vec![1, 2, 4, 8, 16];
        let balanced_b = vec![2, 3, 4, 15, 16, 20];
        assert_eq!(intersect_sorted(&balanced_a, &balanced_b), vec![2, 4, 16]);
    }

    #[test]
    fn planner_reorders_and_branches_by_ascending_cost_and_produces_explain() {
        let doc = build_synthetic_stress_doc();
        let idx = DocumentIndex::build(&doc, 7);
        let planner = QueryPlanner::new(&idx);

        let expr = QueryExpr::And(vec![
            QueryExpr::TextContains("ar".to_string()),
            QueryExpr::InSection(0),
            QueryExpr::ExactToken("quantum".to_string()),
            QueryExpr::FieldEquals {
                name: "nonexistent".to_string(),
                value: "none".to_string(),
            },
        ]);

        let plan = planner.plan(&expr);
        assert_eq!(plan.index_revision, 7);
        assert_eq!(plan.root.strategy, AccessStrategy::GallopingIntersect);
        assert_eq!(plan.root.children.len(), 4);

        for pair in plan.root.children.windows(2) {
            assert!(
                pair[0].estimated_cost <= pair[1].estimated_cost,
                "expected ascending cost: {} <= {}",
                pair[0].estimated_cost,
                pair[1].estimated_cost
            );
        }
        assert!(matches!(
            plan.root.children[0].strategy,
            AccessStrategy::FieldHashLookup { .. }
        ));
        assert!(matches!(
            plan.root.children[3].strategy,
            AccessStrategy::LinearFallbackScan { .. }
        ));

        let explain = plan.explain();
        assert!(explain.contains("QUERY PLAN (rev=7"));
        assert!(explain.contains("GallopingIntersect"));
        assert!(explain.contains("FieldHashLookup"));
        assert!(explain.contains("LinearFallbackScan"));
    }

    #[test]
    fn indexed_execution_equals_linear_scan_across_all_predicates() {
        let doc = build_synthetic_stress_doc();
        let idx = DocumentIndex::build(&doc, 1);
        let planner = QueryPlanner::new(&idx);

        let queries = vec![
            QueryExpr::TextContains("quantum".to_string()),
            QueryExpr::TextContains("50".to_string()),
            QueryExpr::ExactToken("zephyr".to_string()),
            QueryExpr::RegexMatch(r"Quantum\s+(Engine|mechanics)".to_string()),
            QueryExpr::PhraseMatch(vec!["quarterly".to_string(), "metrics".to_string()]),
            QueryExpr::Proximity {
                terms: vec!["quantum".to_string(), "zephyr".to_string()],
                max_distance: 8,
            },
            QueryExpr::FieldEquals {
                name: "department".to_string(),
                value: "Platform".to_string(),
            },
            QueryExpr::InSection(1),
            QueryExpr::InTable,
            QueryExpr::HasEquation,
            QueryExpr::HasControl(ControlKindFilter::Equation),
            QueryExpr::And(vec![
                QueryExpr::InSection(0),
                QueryExpr::InTable,
                QueryExpr::TextContains("quantum".to_string()),
            ]),
            QueryExpr::And(vec![
                QueryExpr::InSection(0),
                QueryExpr::HasEquation,
                QueryExpr::TextContains("alpha".to_string()),
            ]),
            QueryExpr::Or(vec![
                QueryExpr::ExactToken("zephyr".to_string()),
                QueryExpr::FieldEquals {
                    name: "status".to_string(),
                    value: "Approved".to_string(),
                },
            ]),
            QueryExpr::And(vec![
                QueryExpr::InSection(1),
                QueryExpr::Not(Box::new(QueryExpr::HasEquation)),
            ]),
        ];

        for expr in queries {
            let indexed = planner.run_query(&expr);
            let linear = run_linear_scan(&doc, &expr);
            let idx_locs: Vec<_> = indexed
                .hits
                .iter()
                .map(|h| (&h.location, h.char_offset, &h.snippet))
                .collect();
            let lin_locs: Vec<_> = linear
                .iter()
                .map(|h| (&h.location, h.char_offset, &h.snippet))
                .collect();
            assert_eq!(
                idx_locs, lin_locs,
                "indexed vs linear mismatch for expr: {expr:?}"
            );
        }
    }

    #[test]
    fn bitset_word_aligned_ops_and_tzcnt_iter_ones() {
        let mut a = BitSet::with_len(260);
        let mut b = BitSet::with_len(260);

        for idx in [0usize, 1, 63, 64, 65, 127, 128, 199, 255] {
            a.set(idx);
        }
        for idx in [1usize, 63, 64, 128, 130, 255, 259] {
            b.set(idx);
        }

        let a_ones: Vec<usize> = a.iter_ones().collect();
        assert_eq!(a_ones, vec![0, 1, 63, 64, 65, 127, 128, 199, 255]);
        assert_eq!(a.count_ones(), 9);

        let mut and_bs = a.clone();
        and_bs.and_inplace(&b);
        assert_eq!(
            and_bs.iter_ones().collect::<Vec<_>>(),
            vec![1, 63, 64, 128, 255]
        );
        assert_eq!(and_bs.count_ones(), 5);

        let mut or_bs = a.clone();
        or_bs.or_inplace(&b);
        assert_eq!(
            or_bs.iter_ones().collect::<Vec<_>>(),
            vec![0, 1, 63, 64, 65, 127, 128, 130, 199, 255, 259]
        );
        assert_eq!(or_bs.count_ones(), 11);

        let mut diff_bs = a.clone();
        diff_bs.andnot_inplace(&b);
        assert_eq!(
            diff_bs.iter_ones().collect::<Vec<_>>(),
            vec![0, 65, 127, 199]
        );
        assert_eq!(diff_bs.count_ones(), 4);
    }

    #[test]
    fn algebraic_rewrite_flattens_dedups_and_folds_contradictions_to_zero_cost() {
        let raw = QueryExpr::And(vec![
            QueryExpr::And(vec![
                QueryExpr::InSection(0),
                QueryExpr::Not(Box::new(QueryExpr::Not(Box::new(QueryExpr::InTable)))),
            ]),
            QueryExpr::InTable,
            QueryExpr::And(vec![]),
        ]);
        let rewritten = rewrite_query(&raw);
        assert_eq!(
            rewritten,
            QueryExpr::And(vec![QueryExpr::InSection(0), QueryExpr::InTable])
        );

        let raw_or = QueryExpr::Or(vec![
            QueryExpr::Or(vec![QueryExpr::HasEquation, QueryExpr::Or(vec![])]),
            QueryExpr::HasEquation,
        ]);
        assert_eq!(rewrite_query(&raw_or), QueryExpr::HasEquation);

        // De Morgan: Not(Or([InTable, HasEquation])) -> And([Not(InTable), Not(HasEquation)])
        let demorgan = QueryExpr::Not(Box::new(QueryExpr::Or(vec![
            QueryExpr::InTable,
            QueryExpr::HasEquation,
        ])));
        assert_eq!(
            rewrite_query(&demorgan),
            QueryExpr::And(vec![
                QueryExpr::Not(Box::new(QueryExpr::InTable)),
                QueryExpr::Not(Box::new(QueryExpr::HasEquation)),
            ])
        );

        // Absorption: And([InTable, Or([InTable, HasEquation])]) -> InTable
        let absorb_and = QueryExpr::And(vec![
            QueryExpr::InTable,
            QueryExpr::Or(vec![QueryExpr::InTable, QueryExpr::HasEquation]),
        ]);
        assert_eq!(rewrite_query(&absorb_and), QueryExpr::InTable);

        // Absorption: Or([InTable, And([InTable, HasEquation])]) -> InTable
        let absorb_or = QueryExpr::Or(vec![
            QueryExpr::InTable,
            QueryExpr::And(vec![QueryExpr::InTable, QueryExpr::HasEquation]),
        ]);
        assert_eq!(rewrite_query(&absorb_or), QueryExpr::InTable);

        // Style contradiction: bold=true AND bold=false -> Empty
        let style_contra = QueryExpr::And(vec![
            QueryExpr::StyleMatches(StyleFilter {
                bold: Some(true),
                ..StyleFilter::default()
            }),
            QueryExpr::StyleMatches(StyleFilter {
                bold: Some(false),
                ..StyleFilter::default()
            }),
        ]);
        assert_eq!(rewrite_query(&style_contra), QueryExpr::Or(vec![]));

        let doc = build_synthetic_stress_doc();
        let idx = DocumentIndex::build(&doc, 3);
        let planner = QueryPlanner::new(&idx);

        let contra_sec = QueryExpr::And(vec![
            QueryExpr::InSection(0),
            QueryExpr::InSection(1),
            QueryExpr::TextContains("quantum".to_string()),
        ]);
        assert_eq!(rewrite_query(&contra_sec), QueryExpr::Or(vec![]));
        let plan = planner.plan(&contra_sec);
        assert_eq!(plan.root.strategy, AccessStrategy::EmptyResult);
        assert_eq!(plan.root.estimated_rows, 0);
        assert_eq!(plan.root.estimated_cost, 0.0);
        assert!(planner.run_query(&contra_sec).hits.is_empty());

        let contra_not = QueryExpr::And(vec![
            QueryExpr::InTable,
            QueryExpr::Not(Box::new(QueryExpr::InTable)),
        ]);
        let plan_not = planner.plan(&contra_not);
        assert_eq!(plan_not.root.strategy, AccessStrategy::EmptyResult);
        assert_eq!(plan_not.root.estimated_cost, 0.0);
    }

    #[test]
    fn trigram_bitset_prefilter_supports_hangul_and_latin() {
        let doc = DocumentBuilder::new()
            .paragraph("대한민국 공공기관 예산 보고서 2026년")
            .paragraph("행정안전부 표준 공문서 지침")
            .paragraph("Cleanroom Rust HWP engine benchmark")
            .build();
        let idx = DocumentIndex::build(&doc, 1);

        // Verify BitSet postings exist for both Hangul and Latin trigrams
        assert!(idx.trigram_bitsets.contains_key("공공기"));
        assert!(idx.trigram_bitsets.contains_key("보고서"));
        assert!(idx.trigram_bitsets.contains_key("rus"));

        let planner = QueryPlanner::new(&idx);
        let res_ko = planner.run_query(&QueryExpr::TextContains("공공기관".to_string()));
        assert_eq!(res_ko.hits.len(), 1);
        assert!(res_ko.hits[0].snippet.contains("대한민국"));
        assert!(matches!(
            res_ko.plan.root.strategy,
            AccessStrategy::TrigramIndexScan { .. }
        ));

        let res_en = planner.run_query(&QueryExpr::TextContains("Cleanroom".to_string()));
        assert_eq!(res_en.hits.len(), 1);
        assert!(res_en.hits[0].snippet.contains("benchmark"));
    }

    #[test]
    fn bounded_regex_features_anchor_acceleration_and_redos_immunity() {
        // Basic metacharacters, classes, anchors, quantifiers, alternation, Unicode Hangul
        let re = BoundedRegex::compile(r"^예산\s*\d{4}년\s+(총괄|세부)\s+[가-힣]+$").unwrap();
        assert!(re.is_match("예산 2026년 총괄 보고서"));
        assert!(re.is_match("예산2025년 세부 계획서"));
        assert!(!re.is_match("예산 26년 총괄 보고서"));
        assert!(!re.is_match("선행 예산 2026년 총괄 보고서"));

        let re_neg = BoundedRegex::compile(r"code-[^0-9]{2,4}-\w+").unwrap();
        assert!(re_neg.is_match("prefix code-abc-item_1 suffix"));
        assert!(!re_neg.is_match("code-123-item"));

        let re_ci = BoundedRegex::compile(r"(?i)quantum\s+engine").unwrap();
        assert!(re_ci.is_match("QUANTUM   Engine"));
        assert!(re_ci.required_literals().contains(&"quantum".to_string()));
        assert!(re_ci.required_literals().contains(&"engine".to_string()));

        // Catastrophic backtracking / ReDoS immunity test: (a+)+b on 5,000 'a's + 'c'
        let redos_re = BoundedRegex::compile(r"(a+)+b").unwrap();
        let evil_input = format!("{}c", "a".repeat(5_000));
        let t0 = Instant::now();
        assert!(!redos_re.is_match(&evil_input));
        let elapsed_ms = t0.elapsed().as_millis();
        assert!(
            elapsed_ms < 200,
            "Thompson NFA must be ReDoS-immune, took {elapsed_ms}ms"
        );

        // Nested repeat bomb capped safely
        assert!(BoundedRegex::compile(r"a{1000}").is_err());

        // Planner accelerates RegexMatch via RegexAnchorScan using trigram index
        let doc = build_synthetic_stress_doc();
        let idx = DocumentIndex::build(&doc, 2);
        let planner = QueryPlanner::new(&idx);
        let expr = QueryExpr::RegexMatch(r"Quantum\s+Engine\s+\w+".to_string());
        let plan = planner.plan(&expr);
        assert!(matches!(
            plan.root.strategy,
            AccessStrategy::RegexAnchorScan { ref anchors, .. } if anchors.contains(&"quantum".to_string())
        ));
        let res = planner.run_query(&expr);
        assert_eq!(res.hits.len(), 1);
        assert!(res.hits[0].snippet.contains("Quantum Engine License"));
    }

    #[test]
    fn style_bitmap_index_intersects_multiple_attributes_in_o_n_over_64() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs.clear();
        doc.doc_info.fonts.push(FontFace::new(2, "맑은 고딕"));

        let bold_red_cs = doc.doc_info.push_char_shape(CharShape {
            font_ids: [2; 7],
            base_size: HwpUnit::from_pt(16.0),
            bold: true,
            italic: true,
            underline: UnderlineKind::Bottom,
            strikeout: false,
            text_color: ColorRef::rgb(200, 20, 20),
            ..CharShape::default()
        });
        let normal_cs = doc.doc_info.push_char_shape(CharShape {
            font_ids: [0; 7],
            base_size: HwpUnit::from_pt(10.0),
            bold: false,
            text_color: ColorRef::BLACK,
            ..CharShape::default()
        });
        let heading_ps = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Center,
            heading_kind: HeadingKind::Outline,
            heading_level: 1,
            ..ParaShape::default()
        });
        let body_ps = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Left,
            ..ParaShape::default()
        });

        let mut p0 = Paragraph::styled_text(heading_ps, bold_red_cs, "중요 제목");
        p0.runs.push(Run::control(
            bold_red_cs,
            InlineControl::Footnote(Box::new(FootnoteObject {
                number: 1,
                is_endnote: false,
                paragraphs: vec![Paragraph::from_text("각주 설명")],
            })),
        ));
        let mut p1 = Paragraph::styled_text(body_ps, normal_cs, "일반 본문 문단");
        p1.runs.push(Run::control(
            normal_cs,
            InlineControl::Picture(PictureObject {
                bin_item_id: 1,
                width: HwpUnit::from_mm(30.0),
                height: HwpUnit::from_mm(20.0),
                treat_as_char: true,
                wrap_mode: TextWrapMode::TopAndBottom,
                alt_text: "도표".to_string(),
            }),
        ));
        let p2 = Paragraph::styled_text(body_ps, bold_red_cs, "강조된 본문");

        doc.sections[0].paragraphs.push(p0);
        doc.sections[0].paragraphs.push(p1);
        doc.sections[0].paragraphs.push(p2);

        let idx = DocumentIndex::build(&doc, 4);
        let planner = QueryPlanner::new(&idx);

        let filter = StyleFilter {
            bold: Some(true),
            italic: Some(true),
            underline: Some(true),
            font_name: Some("맑은 고딕".to_string()),
            font_size_range_pt: Some((14.0, 18.0)),
            text_color: Some(ColorRef::rgb(200, 20, 20)),
            alignment: Some(Alignment::Center),
            heading_level: Some(1),
            has_footnote: Some(true),
            in_table: Some(false),
            ..StyleFilter::default()
        };
        let expr = QueryExpr::StyleMatches(filter);
        let res = planner.run_query(&expr);
        assert_eq!(res.hits.len(), 1);
        assert!(res.hits[0].snippet.contains("중요 제목"));
        assert!(matches!(
            res.plan.root.strategy,
            AccessStrategy::StyleBitmapScan { .. }
        ));

        // Linear-scan oracle agrees identically
        let linear = run_linear_scan(&doc, &expr);
        assert_eq!(linear.len(), 1);
        assert_eq!(linear[0].location, res.hits[0].location);

        // Picture bitmap filter
        let pic_expr = QueryExpr::StyleMatches(StyleFilter {
            has_picture: Some(true),
            bold: Some(false),
            ..StyleFilter::default()
        });
        let pic_res = planner.run_query(&pic_expr);
        assert_eq!(pic_res.hits.len(), 1);
        assert!(pic_res.hits[0].snippet.contains("일반 본문"));
    }

    #[test]
    fn spatial_index_queries_regions_and_pages_from_text_source_table() {
        let doc = DocumentBuilder::new()
            .paragraph("Header region paragraph on page 0")
            .paragraph("Body region paragraph on page 0")
            .paragraph("Footer region paragraph on page 1")
            .build();

        let mut tst = TextSourceTable::new();
        tst.insert_run(
            LogicalPos::new(0, 0, 0),
            0,
            50.0,
            40.0,
            200.0,
            20.0,
            56.0,
            "Header region paragraph on page 0",
        );
        tst.insert_run(
            LogicalPos::new(0, 1, 0),
            0,
            50.0,
            200.0,
            220.0,
            20.0,
            216.0,
            "Body region paragraph on page 0",
        );
        tst.insert_run(
            LogicalPos::new(0, 2, 0),
            1,
            50.0,
            700.0,
            210.0,
            20.0,
            716.0,
            "Footer region paragraph on page 1",
        );

        let idx = DocumentIndex::build_with_spatial(&doc, 9, &tst);
        let planner = QueryPlanner::new(&idx);

        // Query top region on page 0 -> matches only paragraph 0
        let top_expr = QueryExpr::WithinRect {
            page: 0,
            x: 0.0,
            y: 0.0,
            w: 300.0,
            h: 100.0,
        };
        let top_res = planner.run_query(&top_expr);
        assert_eq!(top_res.hits.len(), 1);
        assert!(top_res.hits[0].snippet.contains("Header region"));
        assert!(matches!(
            top_res.plan.root.strategy,
            AccessStrategy::SpatialIndexScan { page: 0 }
        ));

        // Combine spatial region + text predicate
        let combined = QueryExpr::And(vec![
            QueryExpr::OnPage(0),
            QueryExpr::TextContains("Body region".to_string()),
        ]);
        let comb_res = planner.run_query(&combined);
        assert_eq!(comb_res.hits.len(), 1);
        assert_eq!(comb_res.hits[0].paragraph, 1);

        // Page 1 check
        let p1_res = planner.run_query(&QueryExpr::OnPage(1));
        assert_eq!(p1_res.hits.len(), 1);
        assert!(p1_res.hits[0].snippet.contains("Footer region"));
    }

    #[test]
    fn phrase_and_proximity_queries_rank_with_bm25_and_closeness() {
        let doc = DocumentBuilder::new()
            .paragraph("예산 집행 계획서 최종안입니다")
            .paragraph("예산 관련 세부 검토 후 집행 일정을 수립합니다")
            .paragraph("집행 예산 순서가 바뀐 문장입니다")
            .paragraph("예산 항목과 아주 멀리 떨어져 있는 여러 단어들 뒤에 집행 기록이 있습니다")
            .build();
        let idx = DocumentIndex::build(&doc, 1);
        let planner = QueryPlanner::new(&idx);

        // Exact phrase "예산 집행" matches ONLY paragraph 0
        let phrase_expr = QueryExpr::PhraseMatch(vec!["예산".to_string(), "집행".to_string()]);
        let phrase_res = planner.run_query(&phrase_expr);
        assert_eq!(phrase_res.hits.len(), 1);
        assert!(phrase_res.hits[0].snippet.starts_with("예산 집행"));

        // Proximity within max_distance=5 matches paragraphs 0 (dist=1), 1 (dist=5), 2 (dist=1), NOT paragraph 3
        let prox_expr = QueryExpr::Proximity {
            terms: vec!["예산".to_string(), "집행".to_string()],
            max_distance: 5,
        };
        let opts = QueryOptions {
            limit: None,
            offset: 0,
            sort_by_score: true,
        };
        let prox_res = planner.run_query_with_options(&prox_expr, &opts);
        assert_eq!(prox_res.scored_hits.len(), 3);
        // Closer hits (distance=1) rank strictly higher than distant hit (distance=5)
        assert!(prox_res.scored_hits[0].score > prox_res.scored_hits[2].score);
        assert!(
            prox_res.scored_hits[2]
                .hit
                .snippet
                .contains("세부 검토 후 집행")
        );
    }

    #[test]
    fn explain_plan_reports_estimated_vs_actual_rows_index_hits_and_json() {
        let doc = build_synthetic_stress_doc();
        let idx = DocumentIndex::build(&doc, 42);
        let planner = QueryPlanner::new(&idx);

        let expr = QueryExpr::And(vec![
            QueryExpr::InSection(0),
            QueryExpr::InTable,
            QueryExpr::TextContains("Quantum".to_string()),
        ]);
        let explain = planner.explain(&expr);
        assert_eq!(explain.index_revision, 42);
        assert_eq!(explain.actual_rows, Some(1));
        assert!(explain.index_hits >= 3);

        let text = explain.to_text();
        assert!(text.contains("EXPLAIN PLAN (rev=42"));
        assert!(text.contains("actual_rows=1"));
        assert!(text.contains("GallopingIntersect"));
        assert!(text.contains("TrigramIndexScan"));

        let json = explain.to_json().expect("valid json");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        assert_eq!(parsed["index_revision"], 42);
        assert_eq!(parsed["actual_rows"], 1);
    }

    #[test]
    fn bm25_scoring_ranks_higher_tf_and_shorter_docs_first_with_pagination() {
        let doc = DocumentBuilder::new()
            .title("BM25 Scoring Test")
            .paragraph("합계 항목이 여기에 한 번 있고 아주 긴 설명 문장이 뒤에 계속 이어지면서 토큰 길이가 길어집니다 하나 둘 셋 넷 다섯 여섯 일곱 여덟 아홉 열")
            .paragraph("합계 합계 합계 요약")
            .paragraph("합계 요약")
            .paragraph("관련 없는 일반 본문 문단입니다")
            .build();
        let core = DocumentCore::new(doc);

        let expr = QueryExpr::TextContains("합계".to_string());
        let opts = QueryOptions {
            limit: None,
            offset: 0,
            sort_by_score: true,
        };
        let res = core.run_query_with_options(&expr, &opts);
        assert_eq!(res.scored_hits.len(), 3);

        assert!(res.scored_hits[0].hit.snippet.contains("합계 합계 합계"));
        assert_eq!(res.scored_hits[1].hit.snippet, "합계 요약");
        assert!(
            res.scored_hits[2]
                .hit
                .snippet
                .contains("토큰 길이가 길어집니다")
        );
        assert!(res.scored_hits[0].score > res.scored_hits[1].score);
        assert!(res.scored_hits[1].score > res.scored_hits[2].score);

        let page_opts = QueryOptions {
            limit: Some(1),
            offset: 1,
            sort_by_score: true,
        };
        let paged = core.run_query_with_options(&expr, &page_opts);
        assert_eq!(paged.hits.len(), 1);
        assert_eq!(paged.hits[0].snippet, "합계 요약");
    }

    #[test]
    fn revision_keyed_lru_query_cache_hits_evicts_and_invalidates_on_edit() {
        let mut core = DocumentCore::new(build_synthetic_stress_doc());
        let expr = QueryExpr::And(vec![
            QueryExpr::InSection(0),
            QueryExpr::TextContains("quarterly".to_string()),
        ]);

        let _ = core.document_index();

        let cold = core.run_query_shared(&expr);
        assert!(!cold.cache_hit);
        assert_eq!(core.query_cache_stats().misses, 1);
        assert_eq!(core.query_cache_stats().hits, 0);

        let t0 = Instant::now();
        let warm1 = core.run_query_shared(&expr);
        let warm2 = core.run_query_shared(&expr);
        let two_hits_ns = t0.elapsed().as_nanos();

        assert!(warm1.cache_hit);
        assert!(Arc::ptr_eq(&warm1, &warm2));
        assert_eq!(warm1.hits.len(), cold.hits.len());
        assert_eq!(core.query_cache_stats().hits, 2);
        assert!(
            two_hits_ns < 5_000_000,
            "Expected fast cache hit, took {two_hits_ns}ns"
        );

        core.execute(crate::document_core::EditCommand::InsertParagraph {
            section: 0,
            index: 0,
            text: "New quarterly forecast entry".to_string(),
        })
        .unwrap();
        let after_edit = core.run_query_shared(&expr);
        assert!(!after_edit.cache_hit);
        assert_eq!(after_edit.hits.len(), cold.hits.len() + 1);

        let mut small_cache = QueryCache::with_capacity(2);
        let opts = QueryOptions::default();
        let q1 = QueryExpr::InSection(0);
        let q2 = QueryExpr::InSection(1);
        let q3 = QueryExpr::InTable;
        small_cache.insert(1, q1.clone(), opts.clone(), Arc::clone(&cold));
        small_cache.insert(1, q2.clone(), opts.clone(), Arc::clone(&cold));
        assert!(small_cache.get(1, &q1, &opts).is_some());
        small_cache.insert(1, q3.clone(), opts.clone(), Arc::clone(&cold));
        assert_eq!(small_cache.stats().entries, 2);
        assert!(small_cache.get(1, &q1, &opts).is_some());
        assert!(small_cache.get(1, &q3, &opts).is_some());
        assert!(small_cache.get(1, &q2, &opts).is_none());
    }

    #[test]
    fn fluent_query_builder_dx_chains_filters_and_limits() {
        let mut doc = DocumentBuilder::new()
            .title("Fluent DX Test")
            .table_from_rows(
                ["항목", "비고"],
                [["합계 금액 1000", "일반"], ["합계 수식 포함", "계산"]],
            )
            .new_section()
            .paragraph("2절 합계 일반 문단")
            .build();

        if let Some(tbl_run) = doc.sections[0].paragraphs[0]
            .runs
            .iter_mut()
            .find(|r| matches!(r.control, Some(InlineControl::Table(_))))
            && let Some(InlineControl::Table(tbl)) = &mut tbl_run.control
        {
            tbl.rows[2].cells[0].paragraphs[0]
                .runs
                .push(crate::model::Run::control(
                    0,
                    InlineControl::Equation(crate::model::EquationObject::new("SUM = A + B")),
                ));
        }

        let core = DocumentCore::new(doc);

        let res = core
            .query()
            .in_section(0)
            .in_table()
            .contains("합계")
            .has_equation()
            .limit(20)
            .execute();

        assert_eq!(res.hits.len(), 1);
        assert!(res.hits[0].snippet.contains("합계 수식 포함"));

        let scored = core
            .query()
            .contains("합계")
            .ranked()
            .limit(2)
            .execute_scored();
        assert_eq!(scored.len(), 2);
        assert!(scored[0].score >= scored[1].score);
    }
}
