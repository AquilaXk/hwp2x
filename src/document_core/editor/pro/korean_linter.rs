//! Real-Time Korean Orthography & Spacing Linter (`한글 맞춤법 / 띄어쓰기 검사기`).
//!
//! Pure-Rust, zero-dependency, WASM-safe rule engine providing:
//! - Dependent noun spacing (`것`, `수`, `때`, `뿐`, `대로`, `만큼`, `줄`, `바`, `채`, `듯`)
//!   using Hangul jongseong morphological checks (`-ㄹ/-ㄴ/-는`) to prevent false positives on
//!   valid particles (`법대로`, `마음대로`, `너만큼`) and Sino-Korean nouns (`함수`, `변수`, `점수`).
//! - Number + unit counter spacing (`한 개`, `두 명`, `3 개`, `5 명`, `1000 원`, `년/월/일`).
//! - Auxiliary verb spacing (`하고 있다`, `먹고 싶다`, `해야 한다`, `하지 않다`, `하지 못하다`).
//! - Frequently confused Korean spellings: `되/돼`, `안/않`, `로서/로써`, `데/대`, `맞히다/맞추다`,
//!   `어떡해/어떻게`, plus classic typos (`-ㄹ께`, `몇일`, `금새`, `역활`, `어의없다`, `왠일`, `설레임`).
//! - Duplicate punctuation & whitespace hygiene (`  `, `,,`, `..`, ` ,`, ` .`).
//! - Incremental per-paragraph hash caching and atomic one-click / batch quick-fix application.

use crate::document_core::DocumentCore;
use crate::document_core::editor::cursor::{
    EditorPosition, NodePath, TextCoordinateMap, editable_text, resolve_paragraph,
    resolve_paragraph_mut,
};
use crate::document_core::editor::ime::dirty_region_for_path;
use crate::document_core::editor::pro::keymap_palette::decompose_hangul_syllable;
use crate::document_core::editor::{
    char_shape_at_position, commit_editor_mutation, delete_byte_range_in_paragraph,
    insert_text_in_paragraph,
};
use crate::error::{Hwp2xError, Result};
use crate::model::{Document, InlineControl};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------------------
// Diagnostic & Configuration Data Model
// ---------------------------------------------------------------------------

/// Visual squiggle severity for a [`LintDiagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LintSeverity {
    /// Orthography / spelling error (red wavy underline).
    Error,
    /// Korean spacing / grammatical usage issue (green/blue wavy underline).
    Warning,
    /// Typographic or optional spacing recommendation (purple dotted underline).
    Style,
}

/// Linguistic category of a Korean lint finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LintCategory {
    SpacingDependentNoun,
    SpacingCounter,
    SpacingAuxiliaryVerb,
    SpellingConfusable,
    Punctuation,
}

impl LintCategory {
    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::SpacingDependentNoun => "의존 명사 띄어쓰기",
            Self::SpacingCounter => "단위 명사 띄어쓰기",
            Self::SpacingAuxiliaryVerb => "보조 용언 띄어쓰기",
            Self::SpellingConfusable => "맞춤법 / 혼동 어휘",
            Self::Punctuation => "문장 부호 / 공백",
        }
    }
}

/// One-click replacement edit attached to a [`LintDiagnostic`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickFix {
    pub title: String,
    pub replacement: String,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Complete diagnostic finding produced by [`KoreanLinter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LintDiagnostic {
    pub id: u64,
    pub rule_code: String,
    pub category: LintCategory,
    pub severity: LintSeverity,
    pub path: NodePath,
    pub byte_start: usize,
    pub byte_end: usize,
    pub char_start: usize,
    pub char_end: usize,
    pub original_text: String,
    pub message_ko: String,
    pub explanation_ko: String,
    pub quick_fixes: Vec<QuickFix>,
}

impl LintDiagnostic {
    pub fn primary_fix(&self) -> Option<&QuickFix> {
        self.quick_fixes.first()
    }
}

/// Feature toggles and user dictionary for [`KoreanLinter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinterConfig {
    pub check_dependent_nouns: bool,
    pub check_counters: bool,
    pub check_arabic_date_units: bool,
    pub check_auxiliary_verbs: bool,
    pub check_confusable_spellings: bool,
    pub check_punctuation: bool,
    pub check_tables: bool,
    pub max_diagnostics_per_paragraph: usize,
    #[serde(default)]
    pub ignored_rules: BTreeSet<String>,
    #[serde(default)]
    pub user_dictionary: BTreeSet<String>,
}

impl Default for LinterConfig {
    fn default() -> Self {
        Self {
            check_dependent_nouns: true,
            check_counters: true,
            check_arabic_date_units: true,
            check_auxiliary_verbs: true,
            check_confusable_spellings: true,
            check_punctuation: true,
            check_tables: true,
            max_diagnostics_per_paragraph: 64,
            ignored_rules: BTreeSet::new(),
            user_dictionary: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct CachedParagraphLint {
    text_hash: u64,
    diagnostics: Vec<LintDiagnostic>,
}

/// Stateful incremental Korean orthography and spacing linter.
#[derive(Debug, Clone)]
pub struct KoreanLinter {
    pub config: LinterConfig,
    cache: BTreeMap<NodePath, CachedParagraphLint>,
    next_id: u64,
}

impl Default for KoreanLinter {
    fn default() -> Self {
        Self::new()
    }
}

impl KoreanLinter {
    pub fn new() -> Self {
        Self {
            config: LinterConfig::default(),
            cache: BTreeMap::new(),
            next_id: 1,
        }
    }

    pub fn with_config(config: LinterConfig) -> Self {
        Self {
            config,
            cache: BTreeMap::new(),
            next_id: 1,
        }
    }

    pub fn add_dictionary_word(&mut self, word: impl Into<String>) {
        self.config.user_dictionary.insert(word.into());
        self.cache.clear();
    }

    pub fn ignore_rule(&mut self, rule_code: impl Into<String>) {
        self.config.ignored_rules.insert(rule_code.into());
        self.cache.clear();
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    pub fn invalidate_paragraph(&mut self, path: &NodePath) {
        self.cache.remove(path);
    }

    /// Lint a single raw paragraph text string directly (useful for live typing previews & tests).
    pub fn lint_text(&mut self, path: &NodePath, text: &str) -> Vec<LintDiagnostic> {
        let hash = fnv1a64(text.as_bytes());
        if let Some(cached) = self.cache.get(path)
            && cached.text_hash == hash
        {
            return cached.diagnostics.clone();
        }
        let diags = self.analyze_paragraph(path, text);
        self.cache.insert(
            path.clone(),
            CachedParagraphLint {
                text_hash: hash,
                diagnostics: diags.clone(),
            },
        );
        diags
    }

    /// Incrementally lint every body (and optionally table-cell) paragraph in `doc`,
    /// reusing cached diagnostics for unchanged paragraphs and pruning stale paths.
    pub fn lint_document(&mut self, doc: &Document) -> Vec<LintDiagnostic> {
        let mut active_paths = BTreeSet::new();
        let mut all_diags = Vec::new();

        for (s_idx, sec) in doc.sections.iter().enumerate() {
            for (p_idx, para) in sec.paragraphs.iter().enumerate() {
                let path = NodePath::body(s_idx, p_idx);
                active_paths.insert(path.clone());
                let text = editable_text(para);
                all_diags.extend(self.lint_text(&path, &text));

                if self.config.check_tables {
                    let mut table_idx = 0usize;
                    for run in &para.runs {
                        if let Some(InlineControl::Table(tbl)) = &run.control {
                            for (r_idx, row) in tbl.rows.iter().enumerate() {
                                for cell in &row.cells {
                                    let c_idx = usize::from(cell.col);
                                    for (cp_idx, cp) in cell.paragraphs.iter().enumerate() {
                                        let cpath = NodePath::table_cell(
                                            s_idx, p_idx, table_idx, r_idx, c_idx, cp_idx,
                                        );
                                        active_paths.insert(cpath.clone());
                                        let ctext = editable_text(cp);
                                        all_diags.extend(self.lint_text(&cpath, &ctext));
                                    }
                                }
                            }
                            table_idx += 1;
                        }
                    }
                }
            }
        }

        self.cache.retain(|k, _| active_paths.contains(k));
        all_diags
    }

    /// Return all cached diagnostics currently held across the document.
    pub fn cached_diagnostics(&self) -> Vec<LintDiagnostic> {
        self.cache
            .values()
            .flat_map(|c| c.diagnostics.iter().cloned())
            .collect()
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn analyze_paragraph(&mut self, path: &NodePath, text: &str) -> Vec<LintDiagnostic> {
        if text.is_empty() {
            return Vec::new();
        }
        let mut raw: Vec<RawFinding> = Vec::new();
        let tokens = scan_eojeols(text);

        if self.config.check_dependent_nouns {
            check_dependent_nouns(&tokens, &mut raw);
        }
        if self.config.check_auxiliary_verbs {
            check_auxiliary_verbs(&tokens, &mut raw);
        }
        if self.config.check_counters {
            check_number_counters(&tokens, self.config.check_arabic_date_units, &mut raw);
        }
        if self.config.check_confusable_spellings {
            check_confusable_spellings(&tokens, text, &mut raw);
        }
        if self.config.check_punctuation {
            check_punctuation(text, &mut raw);
        }

        // Filter ignored rules and user dictionary words.
        raw.retain(|f| {
            if self.config.ignored_rules.contains(f.rule_code) {
                return false;
            }
            let slice = text.get(f.byte_start..f.byte_end).unwrap_or("");
            if self.config.user_dictionary.contains(slice) {
                return false;
            }
            f.byte_start < f.byte_end && f.byte_end <= text.len()
        });

        // Resolve overlaps: prefer longer span first, then higher severity (Error > Warning > Style).
        raw.sort_by(|a, b| {
            a.byte_start
                .cmp(&b.byte_start)
                .then_with(|| (b.byte_end - b.byte_start).cmp(&(a.byte_end - a.byte_start)))
                .then_with(|| a.severity.cmp(&b.severity))
        });

        let mut deduped: Vec<RawFinding> = Vec::with_capacity(raw.len());
        let mut last_end = 0usize;
        for f in raw {
            if f.byte_start >= last_end {
                last_end = f.byte_end;
                deduped.push(f);
            }
        }
        if deduped.len() > self.config.max_diagnostics_per_paragraph {
            deduped.truncate(self.config.max_diagnostics_per_paragraph);
        }

        let coord_map = TextCoordinateMap::build(text);
        let mut out = Vec::with_capacity(deduped.len());
        for f in deduped {
            let id = self.alloc_id();
            let original_text = text[f.byte_start..f.byte_end].to_string();
            let char_start = coord_map.utf8_to_char_index(f.byte_start);
            let char_end = coord_map.utf8_to_char_index(f.byte_end);
            let quick_fixes = f
                .replacements
                .into_iter()
                .map(|(title, replacement)| QuickFix {
                    title,
                    replacement,
                    byte_start: f.byte_start,
                    byte_end: f.byte_end,
                })
                .collect();
            out.push(LintDiagnostic {
                id,
                rule_code: f.rule_code.to_string(),
                category: f.category,
                severity: f.severity,
                path: path.clone(),
                byte_start: f.byte_start,
                byte_end: f.byte_end,
                char_start,
                char_end,
                original_text,
                message_ko: f.message_ko,
                explanation_ko: f.explanation_ko,
                quick_fixes,
            });
        }
        out
    }
}

// ---------------------------------------------------------------------------
// One-Click Quick-Fix & Atomic Batch-Fix Application
// ---------------------------------------------------------------------------

/// Apply a single [`QuickFix`] from `diagnostic` atomically into [`DocumentCore`].
pub fn apply_quick_fix(
    core: &mut DocumentCore,
    diagnostic: &LintDiagnostic,
    fix_index: usize,
) -> Result<EditorPosition> {
    let fix = diagnostic.quick_fixes.get(fix_index).ok_or_else(|| {
        Hwp2xError::InvalidIndex(format!("Quick-fix index {fix_index} out of bounds"))
    })?;
    let path = diagnostic.path.clone();
    let byte_start = fix.byte_start;
    let byte_end = fix.byte_end;
    let replacement = fix.replacement.clone();
    let expected_orig = diagnostic.original_text.clone();
    let dirty = dirty_region_for_path(&path);

    commit_editor_mutation(core, "KoreanLinterQuickFix", dirty, |doc| {
        let para_ref = resolve_paragraph(doc, &path).ok_or_else(|| {
            Hwp2xError::InvalidIndex("Quick-fix target paragraph missing".to_string())
        })?;
        let current_text = editable_text(para_ref);
        if byte_end > current_text.len() || current_text[byte_start..byte_end] != expected_orig {
            return Err(Hwp2xError::Command(
                "Quick-fix span is stale; re-run linter before applying".to_string(),
            ));
        }
        let cs_id = char_shape_at_position(doc, &EditorPosition::new(path.clone(), byte_start));
        let para_mut = resolve_paragraph_mut(doc, &path).ok_or_else(|| {
            Hwp2xError::InvalidIndex("Quick-fix target paragraph missing".to_string())
        })?;
        delete_byte_range_in_paragraph(para_mut, byte_start, byte_end);
        insert_text_in_paragraph(para_mut, byte_start, &replacement, cs_id);
        Ok(EditorPosition::new(path, byte_start + replacement.len()))
    })
}

/// Apply the primary quick-fix for every non-overlapping diagnostic in a single Undoable transaction.
/// Processes paragraphs and spans in strictly reverse byte order so offsets never shift prematurely.
pub fn apply_all_quick_fixes(
    core: &mut DocumentCore,
    diagnostics: &[LintDiagnostic],
) -> Result<usize> {
    let mut fixable: Vec<&LintDiagnostic> = diagnostics
        .iter()
        .filter(|d| !d.quick_fixes.is_empty())
        .collect();
    if fixable.is_empty() {
        return Ok(0);
    }

    // Sort by `(path, byte_start)` descending so edits within each paragraph apply right-to-left.
    fixable.sort_by(|a, b| {
        b.path
            .cmp(&a.path)
            .then_with(|| b.byte_start.cmp(&a.byte_start))
    });

    core.begin_transaction("KoreanLinterApplyAllFixes");
    let mut applied = 0usize;
    let mut last_path: Option<&NodePath> = None;
    let mut last_start = usize::MAX;

    for diag in fixable {
        // Guard against any overlapping diagnostic passed in externally.
        if last_path == Some(&diag.path) && diag.byte_end > last_start {
            continue;
        }
        if apply_quick_fix(core, diag, 0).is_ok() {
            applied += 1;
            last_path = Some(&diag.path);
            last_start = diag.byte_start;
        }
    }

    let _ = core.commit_transaction()?;
    Ok(applied)
}

// ---------------------------------------------------------------------------
// Internal Tokenization & Linguistic Rule Implementations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RawFinding {
    rule_code: &'static str,
    category: LintCategory,
    severity: LintSeverity,
    byte_start: usize,
    byte_end: usize,
    message_ko: String,
    explanation_ko: String,
    replacements: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy)]
struct Eojeol<'a> {
    /// Trimmed of leading/trailing punctuation (`"할수있다."` -> `"할수있다"`).
    core: &'a str,
    core_start: usize,
    core_end: usize,
    trailing_punct: &'a str,
}

fn is_edge_punct(ch: char) -> bool {
    matches!(
        ch,
        '.' | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | '"'
            | '\''
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '·'
            | '…'
            | '~'
    )
}

fn scan_eojeols(text: &str) -> Vec<Eojeol<'_>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                out.push(make_eojeol(text, s, idx));
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        out.push(make_eojeol(text, s, text.len()));
    }
    out
}

fn make_eojeol(text: &str, byte_start: usize, byte_end: usize) -> Eojeol<'_> {
    let raw = &text[byte_start..byte_end];
    let mut lead = 0usize;
    for (i, ch) in raw.char_indices() {
        if is_edge_punct(ch) {
            lead = i + ch.len_utf8();
        } else {
            break;
        }
    }
    let mut trail = raw.len();
    for (i, ch) in raw.char_indices().rev() {
        if i < lead {
            break;
        }
        if is_edge_punct(ch) {
            trail = i;
        } else {
            break;
        }
    }
    let core = &raw[lead..trail];
    let trailing_punct = &raw[trail..];
    Eojeol {
        core,
        core_start: byte_start + lead,
        core_end: byte_start + trail,
        trailing_punct,
    }
}

/// Returns `true` if `ch` is a Hangul syllable carrying the specified jongseong (e.g. `Some('ㄹ')`).
fn has_jongseong(ch: char, target: char) -> bool {
    decompose_hangul_syllable(ch).is_some_and(|(_, _, jong)| jong == Some(target))
}

/// Returns `true` if `prefix` ends with an adnominal modifier (`-ㄹ`, `-ㄴ`, `-는`, `-던`).
fn ends_with_adnominal_r(prefix: &str) -> bool {
    prefix
        .chars()
        .last()
        .is_some_and(|c| has_jongseong(c, 'ㄹ'))
}

fn ends_with_adnominal_n_or_neun(prefix: &str) -> bool {
    let Some(last) = prefix.chars().last() else {
        return false;
    };
    has_jongseong(last, 'ㄴ') || last == '는' || last == '던'
}

fn is_hangul_syllable(ch: char) -> bool {
    let cp = ch as u32;
    (0xAC00..=0xD7A3).contains(&cp)
}

// ---------------------------------------------------------------------------
// Rule Group 1: Dependent Nouns (`의존 명사`: 수, 것, 때, 뿐, 대로, 만큼, 줄, 바, 채, 듯)
// ---------------------------------------------------------------------------

/// High-precision compound patterns for dependent nouns with embedded secondary spacing
/// (e.g. `"할수있다"` -> `"할 수 있다"`).
const COMPOUND_DEPENDENT_PATTERNS: &[(&str, &str, &str)] = &[
    // 수 + 있다/없다/밖에
    (
        "수있다",
        " 수 있다",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있는",
        " 수 있는",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있어",
        " 수 있어",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있습",
        " 수 있습",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있을",
        " 수 있을",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있었",
        " 수 있었",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있고",
        " 수 있고",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있지",
        " 수 있지",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수있나",
        " 수 있나",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없다",
        " 수 없다",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없는",
        " 수 없는",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없어",
        " 수 없어",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없습",
        " 수 없습",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없을",
        " 수 없을",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없었",
        " 수 없었",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없고",
        " 수 없고",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수없지",
        " 수 없지",
        "의존 명사 '수'는 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "수밖에",
        " 수밖에",
        "의존 명사 '수'는 앞 관형어와 띄어 쓰고, 조사 '밖에'는 붙여 씁니다.",
    ),
    // 것 + 같다/이다
    (
        "것같다",
        " 것 같다",
        "의존 명사 '것'은 앞 관형어 및 뒤 '같다'와 띄어 씁니다.",
    ),
    (
        "것같아",
        " 것 같아",
        "의존 명사 '것'은 앞 관형어 및 뒤 '같아'와 띄어 씁니다.",
    ),
    (
        "것같습",
        " 것 같습",
        "의존 명사 '것'은 앞 관형어 및 뒤 '같습니다'와 띄어 씁니다.",
    ),
    (
        "것같은",
        " 것 같은",
        "의존 명사 '것'은 앞 관형어 및 뒤 '같은'과 띄어 씁니다.",
    ),
    (
        "것같네",
        " 것 같네",
        "의존 명사 '것'은 앞 관형어 및 뒤 '같네'와 띄어 씁니다.",
    ),
    // 줄 + 알다/모르다
    (
        "줄안다",
        " 줄 안다",
        "의존 명사 '줄'은 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "줄알았",
        " 줄 알았",
        "의존 명사 '줄'은 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "줄알고",
        " 줄 알고",
        "의존 명사 '줄'은 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "줄모른",
        " 줄 모른",
        "의존 명사 '줄'은 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "줄몰랐",
        " 줄 몰랐",
        "의존 명사 '줄'은 앞뒤 말을 띄어 써야 합니다.",
    ),
    (
        "줄몰라",
        " 줄 몰라",
        "의존 명사 '줄'은 앞뒤 말을 띄어 써야 합니다.",
    ),
];

/// Valid words that superficially resemble `-ㄹ수`, `-ㄴ것`, `-ㄹ때`, `-ㄹ뿐`, `-ㄴ대로`, `-ㄴ만큼`.
const DEPENDENT_NOUN_WHITELIST: &[&str] = &[
    "필수",
    "철수",
    "밀수",
    "절수",
    "탈수",
    "살수",
    "열수",
    "실수",
    "결수",
    "발수",
    "혈수",
    "일수",
    "월수",
    "말수",
    "물수",
    "불수",
    "이것",
    "그것",
    "저것",
    "아무것",
    "어느것",
    "별것",
    "옛것",
    "새것",
    "내것",
    "네것",
    "제것",
    "헌것",
    "딴것",
    "그때",
    "이때",
    "저때",
    "한때",
    "제때",
    "어느때",
    "그뿐",
    "이뿐",
    "너뿐",
    "나뿐",
    "이대로",
    "그대로",
    "저대로",
    "법대로",
    "마음대로",
    "맘대로",
    "원래대로",
    "예정대로",
    "계획대로",
    "뜻대로",
    "말대로",
    "순서대로",
    "차례대로",
    "약속대로",
    "규정대로",
    "원칙대로",
    "이만큼",
    "그만큼",
    "저만큼",
    "얼만큼",
    "어느만큼",
    "하늘만큼",
    "바다만큼",
    "너만큼",
    "나만큼",
    "말만큼",
];

fn check_dependent_nouns(tokens: &[Eojeol<'_>], out: &mut Vec<RawFinding>) {
    for tok in tokens {
        let word = tok.core;
        if word.chars().count() < 2 {
            continue;
        }
        if DEPENDENT_NOUN_WHITELIST
            .iter()
            .any(|&w| word == w || word.starts_with(w))
        {
            continue;
        }

        // 1. Compound multi-space dependent noun patterns (e.g., "할수있다" -> "할 수 있다")
        let mut matched_compound = false;
        for &(pat, rep, expl) in COMPOUND_DEPENDENT_PATTERNS {
            if let Some(pos) = word.find(pat) {
                let prefix = &word[..pos];
                if prefix.is_empty() {
                    continue;
                }
                let valid_prefix = if pat.starts_with("수") || pat.starts_with("줄") {
                    ends_with_adnominal_r(prefix)
                } else {
                    ends_with_adnominal_r(prefix) || ends_with_adnominal_n_or_neun(prefix)
                };
                if valid_prefix {
                    let fixed = format!("{prefix}{rep}{}", &word[(pos + pat.len())..]);
                    out.push(RawFinding {
                        rule_code: "KO-SPC-DEP-COMPOUND",
                        category: LintCategory::SpacingDependentNoun,
                        severity: LintSeverity::Warning,
                        byte_start: tok.core_start,
                        byte_end: tok.core_end,
                        message_ko: format!("띄어쓰기 오류: '{word}' → '{fixed}'"),
                        explanation_ko: expl.to_string(),
                        replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                    });
                    matched_compound = true;
                    break;
                }
            }
        }
        if matched_compound {
            continue;
        }

        // 2. Single-boundary dependent noun splits (`할수`, `할것이다`, `할때`, `할뿐이다`, `원하는대로`, `노력한만큼`, `앉은채`, `할듯`)
        let dep_rules: &[(&str, &str, bool, bool, &str)] = &[
            // (suffix_head, rule_code, accept_r, accept_n_neun, explanation)
            (
                "수",
                "KO-SPC-DEP-SU",
                true,
                false,
                "관형어 뒤의 의존 명사 '수'는 띄어 써야 합니다 (예: 할 수).",
            ),
            (
                "것",
                "KO-SPC-DEP-GEOT",
                true,
                true,
                "관형어 뒤의 의존 명사 '것'은 띄어 써야 합니다 (예: 할 것, 있는 것).",
            ),
            (
                "거야",
                "KO-SPC-DEP-GEO",
                true,
                true,
                "의존 명사 '거(것)'는 앞 관형어와 띄어 써야 합니다 (예: 할 거야).",
            ),
            (
                "거예요",
                "KO-SPC-DEP-GEO",
                true,
                true,
                "의존 명사 '거(것)'는 앞 관형어와 띄어 써야 합니다 (예: 할 거예요).",
            ),
            (
                "때",
                "KO-SPC-DEP-TTAE",
                true,
                false,
                "관형어 뒤의 의존 명사 '때'는 띄어 써야 합니다 (예: 할 때, 있을 때).",
            ),
            (
                "뿐",
                "KO-SPC-DEP-PPUN",
                true,
                false,
                "관형어('-ㄹ/을') 뒤의 의존 명사 '뿐'은 띄어 써야 합니다 (예: 할 뿐이다).",
            ),
            (
                "대로",
                "KO-SPC-DEP-DAERO",
                true,
                true,
                "관형어 뒤의 의존 명사 '대로'는 띄어 써야 합니다 (예: 원하는 대로, 말한 대로).",
            ),
            (
                "만큼",
                "KO-SPC-DEP-MANKEUM",
                true,
                true,
                "관형어 뒤의 의존 명사 '만큼'은 띄어 써야 합니다 (예: 노력한 만큼, 할 만큼).",
            ),
            (
                "줄",
                "KO-SPC-DEP-JUL",
                true,
                false,
                "관형어 뒤의 의존 명사 '줄'은 띄어 써야 합니다 (예: 할 줄).",
            ),
            (
                "채",
                "KO-SPC-DEP-CHAE",
                false,
                true,
                "관형어 뒤의 의존 명사 '채'는 띄어 써야 합니다 (예: 앉은 채).",
            ),
            (
                "듯",
                "KO-SPC-DEP-DEUT",
                true,
                true,
                "관형어 뒤의 의존 명사 '듯'은 띄어 써야 합니다 (예: 할 듯, 있는 듯).",
            ),
        ];

        for &(dep, rule_code, accept_r, accept_n, expl) in dep_rules {
            if let Some(split_pos) = find_dependent_noun_split(word, dep, accept_r, accept_n) {
                let fixed = format!("{} {}", &word[..split_pos], &word[split_pos..]);
                out.push(RawFinding {
                    rule_code,
                    category: LintCategory::SpacingDependentNoun,
                    severity: LintSeverity::Warning,
                    byte_start: tok.core_start,
                    byte_end: tok.core_end,
                    message_ko: format!("의존 명사 띄어쓰기: '{word}' → '{fixed}'"),
                    explanation_ko: expl.to_string(),
                    replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                });
                break;
            }
        }
    }
}

/// Allowed tail particles/copulas immediately following a dependent noun (`수/것/때/뿐/대로/만큼/채/듯`).
fn is_valid_dependent_noun_tail(dep: &str, tail: &str) -> bool {
    if tail.is_empty() {
        return true;
    }
    match dep {
        "수" => matches!(
            tail,
            "가" | "는" | "도" | "만" | "를" | "밖에" | "로" | "까지" | "조차"
        ),
        "것" => matches!(
            tail,
            "이" | "은"
                | "을"
                | "도"
                | "만"
                | "이다"
                | "입니다"
                | "이에요"
                | "이야"
                | "이고"
                | "이며"
                | "이면"
                | "이라"
                | "이라고"
                | "이라는"
                | "으로"
                | "에서"
                | "까지"
                | "처럼"
                | "보다"
                | "같이"
        ),
        "거야" | "거예요" => false,
        "때" => matches!(
            tail,
            "에" | "는" | "가" | "도" | "만" | "마다" | "부터" | "까지" | "보다" | "쯤"
        ),
        "뿐" => matches!(
            tail,
            "이다" | "입니다" | "이에요" | "이야" | "이고" | "이지" | "인데" | "이라면" | "만"
        ),
        "대로" => matches!(tail, "다" | "이다" | "야" | "요" | "만" | "는"),
        "만큼" => matches!(tail, "은" | "도" | "만" | "이나" | "의" | "이다"),
        "줄" => matches!(tail, "을" | "도" | "만" | "은" | "로" | "이야" | "이다"),
        "채" => matches!(tail, "로" | "다" | "이다"),
        "듯" => matches!(
            tail,
            "이" | "하다" | "합니다" | "해" | "한" | "싶다" | "싶어"
        ),
        _ => false,
    }
}

fn find_dependent_noun_split(
    word: &str,
    dep: &str,
    accept_r: bool,
    accept_n: bool,
) -> Option<usize> {
    let mut search_from = 0usize;
    while let Some(rel) = word[search_from..].find(dep) {
        let pos = search_from + rel;
        let prefix = &word[..pos];
        let tail = &word[(pos + dep.len())..];

        if !prefix.is_empty() && is_valid_dependent_noun_tail(dep, tail) {
            // Avoid 1-char noun stems for `수` unless known verb adnominal (`할/될/갈/올/볼/알/쓸/줄/낼/살/풀/열`).
            let prefix_chars = prefix.chars().count();
            let ok_modifier = (accept_r && ends_with_adnominal_r(prefix))
                || (accept_n && ends_with_adnominal_n_or_neun(prefix));
            if ok_modifier {
                if dep == "수" && prefix_chars == 1 {
                    let known_single = matches!(
                        prefix,
                        "할" | "될" | "갈" | "올" | "볼" | "알" | "쓸" | "줄" | "낼" | "풀" | "열"
                    );
                    if !known_single {
                        search_from = pos + dep.len();
                        continue;
                    }
                }
                if dep == "때" && prefix_chars == 1 {
                    let known_single = matches!(
                        prefix,
                        "할" | "될" | "갈" | "올" | "볼" | "쓸" | "줄" | "낼" | "잘" | "놀"
                    );
                    if !known_single {
                        search_from = pos + dep.len();
                        continue;
                    }
                }
                if dep == "뿐" && prefix_chars == 1 {
                    let known_single = matches!(prefix, "할" | "될" | "일" | "갈" | "올" | "볼");
                    if !known_single {
                        search_from = pos + dep.len();
                        continue;
                    }
                }
                if (dep == "대로" || dep == "만큼") && prefix_chars == 1 {
                    let known_single = matches!(prefix, "할" | "될" | "한" | "된" | "갈" | "올");
                    if !known_single {
                        search_from = pos + dep.len();
                        continue;
                    }
                }
                if dep == "것" && prefix_chars == 1 {
                    let known_single = matches!(
                        prefix,
                        "할" | "될"
                            | "한"
                            | "된"
                            | "갈"
                            | "올"
                            | "볼"
                            | "큰"
                            | "긴"
                            | "쓴"
                            | "산"
                            | "본"
                    );
                    if !known_single {
                        search_from = pos + dep.len();
                        continue;
                    }
                }
                return Some(pos);
            }
        }
        search_from = pos + dep.len();
    }
    None
}

// ---------------------------------------------------------------------------
// Rule Group 2: Auxiliary Verbs (`보조 용언 띄어쓰기`)
// ---------------------------------------------------------------------------

const AUX_VERB_FUSED_SUFFIXES: &[(&str, &str, &str)] = &[
    // -고 있다
    (
        "고있다",
        "고 있다",
        "본용언과 보조 용언 '-고 있다'는 띄어 씁니다.",
    ),
    (
        "고있는",
        "고 있는",
        "본용언과 보조 용언 '-고 있는'은 띄어 씁니다.",
    ),
    (
        "고있어",
        "고 있어",
        "본용언과 보조 용언 '-고 있어'는 띄어 씁니다.",
    ),
    (
        "고있습",
        "고 있습",
        "본용언과 보조 용언 '-고 있습니다'는 띄어 씁니다.",
    ),
    (
        "고있었",
        "고 있었",
        "본용언과 보조 용언 '-고 있었'은 띄어 씁니다.",
    ),
    (
        "고있지",
        "고 있지",
        "본용언과 보조 용언 '-고 있지'는 띄어 씁니다.",
    ),
    // -고 싶다
    (
        "고싶다",
        "고 싶다",
        "본용언과 보조 용언 '-고 싶다'는 띄어 씁니다.",
    ),
    (
        "고싶어",
        "고 싶어",
        "본용언과 보조 용언 '-고 싶어'는 띄어 씁니다.",
    ),
    (
        "고싶은",
        "고 싶은",
        "본용언과 보조 용언 '-고 싶은'은 띄어 씁니다.",
    ),
    (
        "고싶습",
        "고 싶습",
        "본용언과 보조 용언 '-고 싶습니다'는 띄어 씁니다.",
    ),
    (
        "고싶었",
        "고 싶었",
        "본용언과 보조 용언 '-고 싶었'은 띄어 씁니다.",
    ),
    // -야 한다 / -야 된다
    (
        "야한다",
        "야 한다",
        "본용언과 보조 용언 '-야 한다'는 띄어 씁니다.",
    ),
    (
        "야하는",
        "야 하는",
        "본용언과 보조 용언 '-야 하는'은 띄어 씁니다.",
    ),
    (
        "야합니",
        "야 합니",
        "본용언과 보조 용언 '-야 합니다'는 띄어 씁니다.",
    ),
    (
        "야했다",
        "야 했다",
        "본용언과 보조 용언 '-야 했다'는 띄어 씁니다.",
    ),
    (
        "야된다",
        "야 된다",
        "본용언과 보조 용언 '-야 된다'는 띄어 씁니다.",
    ),
    (
        "야되는",
        "야 되는",
        "본용언과 보조 용언 '-야 되는'은 띄어 씁니다.",
    ),
    (
        "야됩니",
        "야 됩니",
        "본용언과 보조 용언 '-야 됩니다'는 띄어 씁니다.",
    ),
    (
        "야돼요",
        "야 돼요",
        "본용언과 보조 용언 '-야 돼요'는 띄어 씁니다.",
    ),
    // -지 않다 / -지 못하다
    (
        "지않다",
        "지 않다",
        "부정 보조 용언 '-지 않다'는 띄어 씁니다.",
    ),
    (
        "지않는",
        "지 않는",
        "부정 보조 용언 '-지 않는'은 띄어 씁니다.",
    ),
    (
        "지않아",
        "지 않아",
        "부정 보조 용언 '-지 않아'는 띄어 씁니다.",
    ),
    (
        "지않았",
        "지 않았",
        "부정 보조 용언 '-지 않았'은 띄어 씁니다.",
    ),
    (
        "지않습",
        "지 않습",
        "부정 보조 용언 '-지 않습니다'는 띄어 씁니다.",
    ),
    (
        "지않고",
        "지 않고",
        "부정 보조 용언 '-지 않고'는 띄어 씁니다.",
    ),
    (
        "지않으",
        "지 않으",
        "부정 보조 용언 '-지 않으'는 띄어 씁니다.",
    ),
    (
        "지않은",
        "지 않은",
        "부정 보조 용언 '-지 않은'은 띄어 씁니다.",
    ),
    (
        "지못하",
        "지 못하",
        "부정 보조 용언 '-지 못하다'는 띄어 씁니다.",
    ),
    (
        "지못했",
        "지 못했",
        "부정 보조 용언 '-지 못했다'는 띄어 씁니다.",
    ),
    (
        "지못한",
        "지 못한",
        "부정 보조 용언 '-지 못한'은 띄어 씁니다.",
    ),
    (
        "지못해",
        "지 못해",
        "부정 보조 용언 '-지 못해'는 띄어 씁니다.",
    ),
];

fn check_auxiliary_verbs(tokens: &[Eojeol<'_>], out: &mut Vec<RawFinding>) {
    for tok in tokens {
        let word = tok.core;
        if word.chars().count() < 4 {
            continue;
        }
        for &(pat, rep, expl) in AUX_VERB_FUSED_SUFFIXES {
            if let Some(pos) = word.find(pat) {
                let prefix = &word[..pos];
                if prefix.is_empty() || !prefix.chars().all(is_hangul_syllable) {
                    continue;
                }
                let fixed = format!("{prefix}{rep}{}", &word[(pos + pat.len())..]);
                out.push(RawFinding {
                    rule_code: "KO-SPC-AUX-VERB",
                    category: LintCategory::SpacingAuxiliaryVerb,
                    severity: LintSeverity::Warning,
                    byte_start: tok.core_start,
                    byte_end: tok.core_end,
                    message_ko: format!("보조 용언 띄어쓰기: '{word}' → '{fixed}'"),
                    explanation_ko: expl.to_string(),
                    replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                });
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Rule Group 3: Number + Unit Counters (`수량 단위 명사 띄어쓰기`)
// ---------------------------------------------------------------------------

const NATIVE_NUMERAL_PREFIXES: &[&str] = &[
    "한", "두", "세", "네", "다섯", "여섯", "일곱", "여덟", "아홉", "열", "몇", "여러",
];

const STRICT_COUNTER_UNITS: &[&str] = &[
    "개", "명", "원", "권", "잔", "병", "마리", "장", "대", "벌", "켤레", "차례", "시간", "달",
    "주",
];

const DATE_COUNTER_UNITS: &[&str] = &["년", "월", "일"];

const COUNTER_WHITELIST: &[&str] = &["세대", "세대가", "세대는", "세대를", "열대", "한명회"];

fn check_number_counters(
    tokens: &[Eojeol<'_>],
    check_arabic_date_units: bool,
    out: &mut Vec<RawFinding>,
) {
    for tok in tokens {
        let word = tok.core;
        if word.chars().count() < 2 {
            continue;
        }

        // Case A: Arabic numeral prefix (e.g. "3개", "5명", "1000원", "2026년", "12월", "21일")
        let digit_end = word
            .char_indices()
            .take_while(|(_, c)| c.is_ascii_digit() || *c == ',')
            .last()
            .map_or(0, |(i, c)| i + c.len_utf8());

        if digit_end > 0 && word[..digit_end].chars().any(|c| c.is_ascii_digit()) {
            let num_part = &word[..digit_end];
            let rest = &word[digit_end..];
            if !rest.is_empty()
                && let Some((unit, severity, rule_code, expl)) =
                    match_unit_prefix(rest, check_arabic_date_units)
            {
                let tail = &rest[unit.len()..];
                if is_counter_tail(tail) {
                    let fixed = format!("{num_part} {rest}");
                    out.push(RawFinding {
                        rule_code,
                        category: LintCategory::SpacingCounter,
                        severity,
                        byte_start: tok.core_start,
                        byte_end: tok.core_end,
                        message_ko: format!("단위 명사 띄어쓰기: '{word}' → '{fixed}'"),
                        explanation_ko: expl.to_string(),
                        replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                    });
                    continue;
                }
            }
        }

        // Case B: Native Korean numeral determiner + unit counter (e.g., "한개" -> "한 개", "두명" -> "두 명")
        if COUNTER_WHITELIST.contains(&word) {
            continue;
        }
        for &num in NATIVE_NUMERAL_PREFIXES {
            if let Some(rest) = word.strip_prefix(num) {
                for &unit in STRICT_COUNTER_UNITS {
                    if let Some(tail) = rest.strip_prefix(unit)
                        && is_counter_tail(tail)
                    {
                        // Avoid false positive on "한대"(slap/campus) or "세원"(tax source) unless unambiguous.
                        if (num == "세" && unit == "원")
                            || (num == "한" && unit == "대" && tail.is_empty())
                        {
                            continue;
                        }
                        let fixed = format!("{num} {rest}");
                        out.push(RawFinding {
                            rule_code: "KO-SPC-COUNTER-NATIVE",
                            category: LintCategory::SpacingCounter,
                            severity: LintSeverity::Warning,
                            byte_start: tok.core_start,
                            byte_end: tok.core_end,
                            message_ko: format!("단위 의존 명사 띄어쓰기: '{word}' → '{fixed}'"),
                            explanation_ko: format!(
                                "수 관형사 '{num}'와 단위 의존 명사 '{unit}'은 띄어 써야 합니다 (한글 맞춤법 제43항)."
                            ),
                            replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                        });
                        break;
                    }
                }
                break;
            }
        }
    }
}

fn match_unit_prefix(
    rest: &str,
    check_arabic_date_units: bool,
) -> Option<(&'static str, LintSeverity, &'static str, &'static str)> {
    for &unit in STRICT_COUNTER_UNITS {
        if rest.starts_with(unit) {
            return Some((
                unit,
                LintSeverity::Warning,
                "KO-SPC-COUNTER-ARABIC",
                "단위를 나타내는 의존 명사(개, 명, 원 등)는 원칙적으로 숫자와 띄어 씁니다 (한글 맞춤법 제43항).",
            ));
        }
    }
    if check_arabic_date_units {
        for &unit in DATE_COUNTER_UNITS {
            if rest.starts_with(unit) {
                return Some((
                    unit,
                    LintSeverity::Style,
                    "KO-SPC-COUNTER-DATE",
                    "년·월·일 단위 명사는 띄어 쓰는 것이 원칙이며, 아라비아 숫자와 함께 붙여 쓰는 것도 허용됩니다.",
                ));
            }
        }
    }
    None
}

fn is_counter_tail(tail: &str) -> bool {
    tail.is_empty()
        || matches!(
            tail,
            "가" | "이"
                | "을"
                | "를"
                | "은"
                | "는"
                | "에"
                | "에서"
                | "의"
                | "로"
                | "으로"
                | "도"
                | "만"
                | "씩"
                | "짜리"
                | "쯤"
                | "이나"
                | "나"
                | "부터"
                | "까지"
                | "동안"
                | "간"
                | "째"
                | "이다"
                | "입니다"
                | "이에요"
                | "과"
                | "와"
        )
}

// ---------------------------------------------------------------------------
// Rule Group 4: Frequently Confused Korean Spellings
// (`되/돼`, `안/않`, `로서/로써`, `데/대`, `맞히다/맞추다`, `어떡해/어떻게`, classics)
// ---------------------------------------------------------------------------

/// Qualification/status nouns that require `로서`/`으로서` (NOT `로써`).
const QUALIFICATION_NOUNS_FOR_ROSEO: &[(&str, &str)] = &[
    ("학생으로써", "학생으로서"),
    ("교사로서", ""), // valid sentinel ignored below
    ("교사로써", "교사로서"),
    ("대표로써", "대표로서"),
    ("의사로써", "의사로서"),
    ("부모로써", "부모로서"),
    ("국민으로써", "국민으로서"),
    ("시민으로써", "시민으로서"),
    ("개발자로써", "개발자로서"),
    ("선생님으로써", "선생님으로서"),
    ("리더로써", "리더로서"),
    ("팀장으로써", "팀장으로서"),
    ("인간으로써", "인간으로서"),
    ("사람으로써", "사람으로서"),
    ("친구로써", "친구로서"),
    ("직장인으로써", "직장인으로서"),
    ("책임자로써", "책임자로서"),
    ("관리자로써", "관리자로서"),
];

/// Tool/means/material nouns that require `로써`/`으로써` (NOT `로서`).
const INSTRUMENT_NOUNS_FOR_ROSSEO: &[(&str, &str)] = &[
    ("대화로서", "대화로써"),
    ("노력으로서", "노력으로써"),
    ("칼로서", "칼로써"),
    ("돈으로서", "돈으로써"),
    ("말로서", "말로써"),
    ("글로서", "글로써"),
    ("힘으로서", "힘으로써"),
    ("법으로서", "법으로써"),
    ("투표로서", "투표로써"),
    ("기술로서", "기술로써"),
    ("데이터로서", "데이터로써"),
    ("무기로서", "무기로써"),
    ("수단으로서", "수단으로써"),
];

/// Unambiguous direct-token spelling replacements `(wrong_prefix_or_exact, fixed, rule_code, explanation, exact_only)`.
const DIRECT_SPELLING_RULES: &[(&str, &str, &str, &str, bool)] = &[
    // 되 / 돼
    (
        "되요",
        "돼요",
        "KO-SPL-DOE-DWAE",
        "'되요'는 잘못된 표기입니다. '되어요'의 준말인 '돼요'를 쓰세요.",
        false,
    ),
    (
        "안되요",
        "안 돼요",
        "KO-SPL-DOE-DWAE",
        "'안되요'는 띄어쓰기와 '되어요' 축약을 적용해 '안 돼요'로 써야 합니다.",
        false,
    ),
    (
        "되서",
        "돼서",
        "KO-SPL-DOE-DWAE",
        "'되어서'의 준말은 '돼서'입니다.",
        false,
    ),
    (
        "되야",
        "돼야",
        "KO-SPL-DOE-DWAE",
        "'되어야'의 준말은 '돼야'입니다.",
        false,
    ),
    (
        "됬",
        "됐",
        "KO-SPL-DOE-DWAE",
        "'되었'의 준말은 '됐'입니다 ('됬'은 없는 글자입니다).",
        false,
    ),
    (
        "돼고",
        "되고",
        "KO-SPL-DOE-DWAE",
        "어미 '-고' 앞에서는 '되-' 어간을 그대로 써서 '되고'가 맞습니다.",
        false,
    ),
    (
        "돼는",
        "되는",
        "KO-SPL-DOE-DWAE",
        "어미 '-는' 앞에서는 '되는'이 맞습니다 ('되어는' X).",
        false,
    ),
    (
        "돼면",
        "되면",
        "KO-SPL-DOE-DWAE",
        "어미 '-면' 앞에서는 '되면'이 맞습니다.",
        false,
    ),
    (
        "돼기",
        "되기",
        "KO-SPL-DOE-DWAE",
        "명사형 어미 '-기' 앞에서는 '되기'가 맞습니다.",
        false,
    ),
    (
        "돼도록",
        "되도록",
        "KO-SPL-DOE-DWAE",
        "어미 '-도록' 앞에서는 '되도록'이 맞습니다.",
        false,
    ),
    (
        "돼었",
        "되었",
        "KO-SPL-DOE-DWAE",
        "'되었다' 또는 준말 '됐다'로 써야 합니다 ('돼었'은 이중 표기입니다).",
        false,
    ),
    // 데 / 대
    (
        "했데요",
        "했대요",
        "KO-SPL-DE-DAE",
        "남에게 들은 내용을 전달할 때는 '-대요(-다고 해요)'를 써야 합니다.",
        true,
    ),
    (
        "갔데요",
        "갔대요",
        "KO-SPL-DE-DAE",
        "남에게 들은 내용을 전달할 때는 '-대요'를 써야 합니다.",
        true,
    ),
    (
        "왔데요",
        "왔대요",
        "KO-SPL-DE-DAE",
        "남에게 들은 내용을 전달할 때는 '-대요'를 써야 합니다.",
        true,
    ),
    (
        "봤데요",
        "봤대요",
        "KO-SPL-DE-DAE",
        "남에게 들은 내용을 전달할 때는 '-대요'를 써야 합니다.",
        true,
    ),
    (
        "좋데요",
        "좋대요",
        "KO-SPL-DE-DAE",
        "전언 표현은 '좋대요(좋다고 해요)'가 맞습니다.",
        true,
    ),
    (
        "있데요",
        "있대요",
        "KO-SPL-DE-DAE",
        "전언 표현은 '있대요(있다고 해요)'가 맞습니다.",
        true,
    ),
    (
        "없데요",
        "없대요",
        "KO-SPL-DE-DAE",
        "전언 표현은 '없대요(없다고 해요)'가 맞습니다.",
        true,
    ),
    (
        "그렇데요",
        "그렇대요",
        "KO-SPL-DE-DAE",
        "전언 표현은 '그렇대요(그렇다고 해요)'가 맞습니다.",
        true,
    ),
    (
        "먹었데요",
        "먹었대요",
        "KO-SPL-DE-DAE",
        "전언 표현은 '먹었대요'가 맞습니다.",
        true,
    ),
    (
        "말했데요",
        "말했대요",
        "KO-SPL-DE-DAE",
        "전언 표현은 '말했대요'가 맞습니다.",
        true,
    ),
    (
        "아닌대요",
        "아닌데요",
        "KO-SPL-DE-DAE",
        "직접 경험/배경 설명은 '-ㄴ데요'를 써서 '아닌데요'가 맞습니다.",
        true,
    ),
    (
        "그런대요",
        "그런데요",
        "KO-SPL-DE-DAE",
        "배경 설명 어미 '-ㄴ데요'를 써서 '그런데요'가 맞습니다.",
        true,
    ),
    (
        "있는대요",
        "있는데요",
        "KO-SPL-DE-DAE",
        "배경 설명 어미 '-는데요'를 써서 '있는데요'가 맞습니다.",
        true,
    ),
    (
        "좋은대요",
        "좋은데요",
        "KO-SPL-DE-DAE",
        "배경 설명 어미 '-ㄴ데요'를 써서 '좋은데요'가 맞습니다.",
        true,
    ),
    // 어떡해 / 어떻게
    (
        "어떻해",
        "어떡해",
        "KO-SPL-EOTTEOKHAE",
        "'어떻게 해'의 준말은 '어떡해'입니다.",
        false,
    ),
    (
        "어떻게해",
        "어떻게 해",
        "KO-SPL-EOTTEOKHAE",
        "'어떻게 해'로 띄어 쓰거나 준말 '어떡해'를 쓰세요.",
        false,
    ),
    // Classic high-frequency Korean typos
    (
        "몇일",
        "며칠",
        "KO-SPL-COMMON",
        "날짜나 기간을 물을 때는 항상 '며칠'로 적습니다 (표준어 규정).",
        false,
    ),
    (
        "금새",
        "금세",
        "KO-SPL-COMMON",
        "'금시에'의 준말은 '금세'입니다.",
        true,
    ),
    (
        "어의없",
        "어이없",
        "KO-SPL-COMMON",
        "'어처구니없다'와 같은 뜻의 표준어는 '어이없다'입니다.",
        false,
    ),
    (
        "역활",
        "역할",
        "KO-SPL-COMMON",
        "'역할(役割)'이 올바른 표기입니다.",
        false,
    ),
    (
        "설레임",
        "설렘",
        "KO-SPL-COMMON",
        "'설레다'의 명사형은 '설렘'입니다.",
        false,
    ),
    (
        "설레여",
        "설레어",
        "KO-SPL-COMMON",
        "'설레다'의 활용형은 '설레어/설레'입니다.",
        false,
    ),
    (
        "오랫만",
        "오랜만",
        "KO-SPL-COMMON",
        "'오래간만'의 준말은 '오랜만'입니다.",
        false,
    ),
    (
        "웬지",
        "왠지",
        "KO-SPL-COMMON",
        "'왜인지'의 준말은 '왠지'입니다.",
        true,
    ),
    (
        "왠일",
        "웬일",
        "KO-SPL-COMMON",
        "'어찌 된 일'은 '웬일'이 맞습니다.",
        false,
    ),
    (
        "왠만",
        "웬만",
        "KO-SPL-COMMON",
        "'어느 정도 괜찮은'은 '웬만하다'가 맞습니다.",
        false,
    ),
    (
        "희안하",
        "희한하",
        "KO-SPL-COMMON",
        "'희한하다(稀罕하다)'가 올바른 표기입니다.",
        false,
    ),
    (
        "일부로",
        "일부러",
        "KO-SPL-COMMON",
        "'고의로'를 뜻하는 부사는 '일부러'입니다.",
        true,
    ),
    (
        "할께",
        "할게",
        "KO-SPL-LGE",
        "의지를 나타내는 어미는 예사소리 '-(으)ㄹ게'로 적습니다.",
        false,
    ),
    (
        "갈께",
        "갈게",
        "KO-SPL-LGE",
        "의지를 나타내는 어미는 '갈게'로 적습니다.",
        false,
    ),
    (
        "볼께",
        "볼게",
        "KO-SPL-LGE",
        "의지를 나타내는 어미는 '볼게'로 적습니다.",
        false,
    ),
    (
        "올께",
        "올게",
        "KO-SPL-LGE",
        "의지를 나타내는 어미는 '올게'로 적습니다.",
        false,
    ),
    (
        "줄께",
        "줄게",
        "KO-SPL-LGE",
        "의지를 나타내는 어미는 '줄게'로 적습니다.",
        false,
    ),
    (
        "먹을께",
        "먹을게",
        "KO-SPL-LGE",
        "의지를 나타내는 어미는 '먹을게'로 적습니다.",
        false,
    ),
    (
        "있을께",
        "있을게",
        "KO-SPL-LGE",
        "의지를 나타내는 어미는 '있을게'로 적습니다.",
        false,
    ),
    (
        "있슴",
        "있음",
        "KO-SPL-COMMON",
        "명사형 어미 '-(으)ㅁ'을 적용해 '있음'으로 적습니다.",
        false,
    ),
    (
        "없슴",
        "없음",
        "KO-SPL-COMMON",
        "명사형 어미 '-(으)ㅁ'을 적용해 '없음'으로 적습니다.",
        false,
    ),
    (
        "했슴",
        "했음",
        "KO-SPL-COMMON",
        "명사형 어미 '-(으)ㅁ'을 적용해 '했음'으로 적습니다.",
        false,
    ),
];

fn check_confusable_spellings(tokens: &[Eojeol<'_>], _text: &str, out: &mut Vec<RawFinding>) {
    for (idx, tok) in tokens.iter().enumerate() {
        let word = tok.core;
        if word.is_empty() {
            continue;
        }

        // 1. Direct spelling rules (되/돼, 데/대, 어떡해, classic typos)
        let mut matched_direct = false;
        for &(wrong, right, code, expl, exact_only) in DIRECT_SPELLING_RULES {
            if exact_only {
                if word == wrong {
                    out.push(RawFinding {
                        rule_code: code,
                        category: LintCategory::SpellingConfusable,
                        severity: LintSeverity::Error,
                        byte_start: tok.core_start,
                        byte_end: tok.core_end,
                        message_ko: format!("맞춤법 오류: '{word}' → '{right}'"),
                        explanation_ko: expl.to_string(),
                        replacements: vec![(format!("'{right}'(으)로 수정"), right.to_string())],
                    });
                    matched_direct = true;
                    break;
                }
            } else if let Some(pos) = word.find(wrong) {
                let fixed = format!("{}{right}{}", &word[..pos], &word[(pos + wrong.len())..]);
                out.push(RawFinding {
                    rule_code: code,
                    category: LintCategory::SpellingConfusable,
                    severity: LintSeverity::Error,
                    byte_start: tok.core_start,
                    byte_end: tok.core_end,
                    message_ko: format!("맞춤법 오류: '{word}' → '{fixed}'"),
                    explanation_ko: expl.to_string(),
                    replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                });
                matched_direct = true;
                break;
            }
        }
        if matched_direct {
            continue;
        }

        // 2. Standalone clause-end `안되` -> `안 돼` (e.g. "하면 안되.", "안되!")
        if word == "안되" {
            out.push(RawFinding {
                rule_code: "KO-SPL-DOE-DWAE",
                category: LintCategory::SpellingConfusable,
                severity: LintSeverity::Error,
                byte_start: tok.core_start,
                byte_end: tok.core_end,
                message_ko: "맞춤법 오류: '안되' → '안 돼'".to_string(),
                explanation_ko: "종결 표현에서는 '되어'의 준말 '돼'를 쓰고 '안'과 띄어 써야 합니다.".to_string(),
                replacements: vec![("'안 돼'(으)로 수정".to_string(), "안 돼".to_string())],
            });
            continue;
        }

        // 3. `로서` vs `로써`
        for &(wrong, right) in QUALIFICATION_NOUNS_FOR_ROSEO {
            if !right.is_empty() && word == wrong {
                out.push(RawFinding {
                    rule_code: "KO-SPL-ROSEO-ROSSEO",
                    category: LintCategory::SpellingConfusable,
                    severity: LintSeverity::Error,
                    byte_start: tok.core_start,
                    byte_end: tok.core_end,
                    message_ko: format!("조사 혼동: '{word}' → '{right}'"),
                    explanation_ko: "지위·신분·자격을 나타낼 때는 '-(으)로서'를 써야 합니다 ('-(으)로써'는 수단·도구).".to_string(),
                    replacements: vec![(format!("'{right}'(으)로 수정"), right.to_string())],
                });
                matched_direct = true;
                break;
            }
        }
        if matched_direct {
            continue;
        }
        for &(wrong, right) in INSTRUMENT_NOUNS_FOR_ROSSEO {
            if word == wrong {
                out.push(RawFinding {
                    rule_code: "KO-SPL-ROSEO-ROSSEO",
                    category: LintCategory::SpellingConfusable,
                    severity: LintSeverity::Error,
                    byte_start: tok.core_start,
                    byte_end: tok.core_end,
                    message_ko: format!("조사 혼동: '{word}' → '{right}'"),
                    explanation_ko: "도구·수단·재료를 나타낼 때는 '-(으)로써'를 써야 합니다 ('-(으)로서'는 지위·자격).".to_string(),
                    replacements: vec![(format!("'{right}'(으)로 수정"), right.to_string())],
                });
                matched_direct = true;
                break;
            }
        }
        if matched_direct {
            continue;
        }

        // 4. `안` / `않` single-token errors (`않되`, `않좋`, `않먹`, `않가`, `않해`, standalone `않` before verb)
        if word == "않" {
            out.push(RawFinding {
                rule_code: "KO-SPL-AN-ANH",
                category: LintCategory::SpellingConfusable,
                severity: LintSeverity::Error,
                byte_start: tok.core_start,
                byte_end: tok.core_end,
                message_ko: "맞춤법 오류: '않' → '안'".to_string(),
                explanation_ko: "용언 앞에서 부정을 나타내는 부사는 '안'(아니)입니다. '않-'은 단독으로 쓸 수 없습니다.".to_string(),
                replacements: vec![("'안'(으)로 수정".to_string(), "안".to_string())],
            });
            continue;
        }
        if let Some(rest) = word.strip_prefix("않")
            && matches!(
                rest.chars().next(),
                Some(
                    '되' | '돼'
                        | '좋'
                        | '먹'
                        | '가'
                        | '해'
                        | '하'
                        | '보'
                        | '봐'
                        | '오'
                        | '와'
                        | '나'
                )
            )
        {
            let fixed = format!("안 {rest}");
            out.push(RawFinding {
                rule_code: "KO-SPL-AN-ANH",
                category: LintCategory::SpellingConfusable,
                severity: LintSeverity::Error,
                byte_start: tok.core_start,
                byte_end: tok.core_end,
                message_ko: format!("맞춤법/띄어쓰기 오류: '{word}' → '{fixed}'"),
                explanation_ko: "부정 부사 '안'을 쓰고 뒤 용언과 띄어 써야 합니다.".to_string(),
                replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
            });
            continue;
        }

        // 5. Cross-eojeol contextual checks using `(prev, cur)` and `(cur, next)`!
        let prev = idx.checked_sub(1).and_then(|i| tokens.get(i));
        let next = tokens.get(idx + 1);

        // 5a. `-지 안았다/안는다/안고/안으면/안다/안아/안은/안을/안습니다` -> `-지 않았다/...`
        if let Some(p) = prev
            && p.core.ends_with('지')
            && p.core.chars().count() >= 2
            && p.trailing_punct.is_empty()
            && let Some(fixed_anh) = fix_an_to_anh_after_ji(word)
        {
            out.push(RawFinding {
                rule_code: "KO-SPL-AN-ANH",
                category: LintCategory::SpellingConfusable,
                severity: LintSeverity::Error,
                byte_start: tok.core_start,
                byte_end: tok.core_end,
                message_ko: format!("맞춤법 오류: '{word}' → '{fixed_anh}'"),
                explanation_ko:
                    "'-지' 뒤에 오는 부정 보조 용언은 '아니하다'의 준말 '않다'를 써야 합니다."
                        .to_string(),
                replacements: vec![(format!("'{fixed_anh}'(으)로 수정"), fixed_anh)],
            });
            continue;
        }

        // 5b. `안 돼지` / `하면 돼지` -> `되지` (while NEVER flagging noun `돼지` "pig"!)
        if word == "돼지"
            && let Some(p) = prev
            && (p.core == "안" || p.core.ends_with('면') || p.core.ends_with('야'))
        {
            out.push(RawFinding {
                rule_code: "KO-SPL-DOE-DWAE",
                category: LintCategory::SpellingConfusable,
                severity: LintSeverity::Error,
                byte_start: tok.core_start,
                byte_end: tok.core_end,
                message_ko: "맞춤법 오류: '돼지' → '되지'".to_string(),
                explanation_ko: "어미 '-지' 앞에서는 '되-' 어간을 써서 '되지'가 맞습니다."
                    .to_string(),
                replacements: vec![("'되지'(으)로 수정".to_string(), "되지".to_string())],
            });
            continue;
        }

        // 5c. `맞히다` vs `맞추다` (contextual object check!)
        if let Some(p) = prev
            && p.trailing_punct.is_empty()
        {
            let target_noun = matches!(
                p.core,
                "정답을"
                    | "답을"
                    | "문제를"
                    | "퀴즈를"
                    | "과녁을"
                    | "수수께끼를"
                    | "정답"
                    | "답"
            );
            let align_noun = matches!(
                p.core,
                "시간을"
                    | "발을"
                    | "입을"
                    | "눈을"
                    | "비위를"
                    | "기준에"
                    | "기준을"
                    | "장단을"
                    | "박자를"
                    | "초점을"
                    | "약속을"
                    | "일정을"
            );
            if target_noun && let Some(fixed) = replace_matchuda_to_matchida(word) {
                out.push(RawFinding {
                    rule_code: "KO-SPL-MATCHIDA",
                    category: LintCategory::SpellingConfusable,
                    severity: LintSeverity::Error,
                    byte_start: tok.core_start,
                    byte_end: tok.core_end,
                    message_ko: format!("어휘 혼동: '{word}' → '{fixed}'"),
                    explanation_ko: "정답·과녁 등을 적중시킬 때는 '맞히다'를 써야 합니다 ('맞추다'는 비교·조정).".to_string(),
                    replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                });
                continue;
            }
            if align_noun && let Some(fixed) = replace_matchida_to_matchuda(word) {
                out.push(RawFinding {
                    rule_code: "KO-SPL-MATCHUDA",
                    category: LintCategory::SpellingConfusable,
                    severity: LintSeverity::Error,
                    byte_start: tok.core_start,
                    byte_end: tok.core_end,
                    message_ko: format!("어휘 혼동: '{word}' → '{fixed}'"),
                    explanation_ko:
                        "시간·기준·박자 등을 서로 어울리게 조정할 때는 '맞추다'를 써야 합니다."
                            .to_string(),
                    replacements: vec![(format!("'{fixed}'(으)로 수정"), fixed)],
                });
                continue;
            }
        }

        // 5d. `어떡해` followed by verb -> `어떻게` (e.g. "어떡해 해야" -> "어떻게 해야")
        if word == "어떡해"
            && tok.trailing_punct.is_empty()
            && let Some(n) = next
            && !n.core.is_empty()
            && n.core.chars().all(is_hangul_syllable)
        {
            out.push(RawFinding {
                rule_code: "KO-SPL-EOTTEOKHAE",
                category: LintCategory::SpellingConfusable,
                severity: LintSeverity::Error,
                byte_start: tok.core_start,
                byte_end: tok.core_end,
                message_ko: "맞춤법 오류: '어떡해' → '어떻게'".to_string(),
                explanation_ko: "뒤의 용언을 꾸미는 부사 자리에는 '어떻게'를 써야 합니다 ('어떡해'는 '어떻게 해'의 준말 서술어).".to_string(),
                replacements: vec![("'어떻게'(으)로 수정".to_string(), "어떻게".to_string())],
            });
            continue;
        }

        // 5e. `어떻게` at sentence end (no following verb!) -> `어떡해` (e.g., "이제 어떻게." / "나 어떻게?")
        let is_sentence_end = !tok.trailing_punct.is_empty() || next.is_none();
        if word == "어떻게" && is_sentence_end {
            out.push(RawFinding {
                rule_code: "KO-SPL-EOTTEOKHAE",
                category: LintCategory::SpellingConfusable,
                severity: LintSeverity::Error,
                byte_start: tok.core_start,
                byte_end: tok.core_end,
                message_ko: "맞춤법 오류: '어떻게' → '어떡해'".to_string(),
                explanation_ko:
                    "문장 끝 서술어 자리에는 '어떻게 해'의 준말인 '어떡해'를 써야 합니다."
                        .to_string(),
                replacements: vec![
                    ("'어떡해'(으)로 수정".to_string(), "어떡해".to_string()),
                    (
                        "'어떻게 해'(으)로 수정".to_string(),
                        "어떻게 해".to_string(),
                    ),
                ],
            });
        }
    }
}

fn fix_an_to_anh_after_ji(word: &str) -> Option<String> {
    let pairs: &[(&str, &str)] = &[
        ("안았다", "않았다"),
        ("안았어", "않았어"),
        ("안았습", "않았습"),
        ("안았는", "않았는"),
        ("안는다", "않는다"),
        ("안는", "않는"),
        ("안다", "않다"),
        ("안고", "않고"),
        ("안으면", "않으면"),
        ("안아", "않아"),
        ("안은", "않은"),
        ("안을", "않을"),
        ("안습니다", "않습니다"),
        ("안네요", "않네요"),
        ("안아요", "않아요"),
        ("안지", "않지"),
    ];
    for &(prefix, fixed) in pairs {
        if let Some(rest) = word.strip_prefix(prefix) {
            return Some(format!("{fixed}{rest}"));
        }
    }
    None
}

fn replace_matchuda_to_matchida(word: &str) -> Option<String> {
    let pairs: &[(&str, &str)] = &[
        ("맞췄", "맞혔"),
        ("맞추", "맞히"),
        ("맞춰", "맞혀"),
        ("맞춘", "맞힌"),
        ("맞출", "맞힐"),
    ];
    for &(wrong, right) in pairs {
        if let Some(rest) = word.strip_prefix(wrong) {
            return Some(format!("{right}{rest}"));
        }
    }
    None
}

fn replace_matchida_to_matchuda(word: &str) -> Option<String> {
    let pairs: &[(&str, &str)] = &[
        ("맞혔", "맞췄"),
        ("맞히", "맞추"),
        ("맞혀", "맞춰"),
        ("맞힌", "맞춘"),
        ("맞힐", "맞출"),
    ];
    for &(wrong, right) in pairs {
        if let Some(rest) = word.strip_prefix(wrong) {
            return Some(format!("{right}{rest}"));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Rule Group 5: Duplicate Punctuation & Whitespace Hygiene
// ---------------------------------------------------------------------------

fn check_punctuation(text: &str, out: &mut Vec<RawFinding>) {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let n = chars.len();
    let mut i = 0usize;

    while i < n {
        let (b_start, ch) = chars[i];

        // 1. Consecutive ASCII spaces (`"  "` -> `" "`) inside non-leading text
        if ch == ' ' && i > 0 && i + 1 < n && chars[i + 1].1 == ' ' {
            let mut j = i + 1;
            while j < n && chars[j].1 == ' ' {
                j += 1;
            }
            let b_end = if j < n { chars[j].0 } else { text.len() };
            out.push(RawFinding {
                rule_code: "KO-PUNC-DOUBLE-SPACE",
                category: LintCategory::Punctuation,
                severity: LintSeverity::Style,
                byte_start: b_start,
                byte_end: b_end,
                message_ko: "중복 공백이 입력되었습니다.".to_string(),
                explanation_ko: "어절 사이에는 공백을 한 칸만 띄어 씁니다.".to_string(),
                replacements: vec![("공백 한 칸으로 수정".to_string(), " ".to_string())],
            });
            i = j;
            continue;
        }

        // 2. Repeated commas `,,` or semicolons `;;`
        if (ch == ',' || ch == ';') && i + 1 < n && chars[i + 1].1 == ch {
            let mut j = i + 1;
            while j < n && chars[j].1 == ch {
                j += 1;
            }
            let b_end = if j < n { chars[j].0 } else { text.len() };
            let single = ch.to_string();
            out.push(RawFinding {
                rule_code: "KO-PUNC-REPEAT",
                category: LintCategory::Punctuation,
                severity: LintSeverity::Warning,
                byte_start: b_start,
                byte_end: b_end,
                message_ko: format!("문장 부호 '{ch}'가 중복되었습니다."),
                explanation_ko: "쉼표나 쌍반점은 한 번만 표기합니다.".to_string(),
                replacements: vec![(format!("'{single}'(으)로 수정"), single)],
            });
            i = j;
            continue;
        }

        // 3. Exactly two consecutive periods `..` (NOT `...` ellipsis!)
        if ch == '.' && i + 1 < n && chars[i + 1].1 == '.' {
            let mut j = i + 1;
            while j < n && chars[j].1 == '.' {
                j += 1;
            }
            let count = j - i;
            if count == 2 {
                let b_end = if j < n { chars[j].0 } else { text.len() };
                out.push(RawFinding {
                    rule_code: "KO-PUNC-DOUBLE-DOT",
                    category: LintCategory::Punctuation,
                    severity: LintSeverity::Warning,
                    byte_start: b_start,
                    byte_end: b_end,
                    message_ko: "마침표가 두 번('..') 입력되었습니다.".to_string(),
                    explanation_ko: "마침표('.') 하나 또는 줄임표('…' / '...')로 통일하세요."
                        .to_string(),
                    replacements: vec![
                        ("마침표 '.'로 수정".to_string(), ".".to_string()),
                        ("줄임표 '…'로 수정".to_string(), "…".to_string()),
                    ],
                });
            }
            i = j;
            continue;
        }

        // 4. Space immediately before comma or period (`" ,"` or `" ."`)
        if ch == ' ' && i + 1 < n && matches!(chars[i + 1].1, ',' | '.') {
            // Avoid flagging `" ..."` ellipsis
            let next_ch = chars[i + 1].1;
            let is_ellipsis = next_ch == '.' && i + 2 < n && chars[i + 2].1 == '.';
            if !is_ellipsis {
                let b_end = chars[i + 1].0 + next_ch.len_utf8();
                out.push(RawFinding {
                    rule_code: "KO-PUNC-SPACE-BEFORE",
                    category: LintCategory::Punctuation,
                    severity: LintSeverity::Style,
                    byte_start: b_start,
                    byte_end: b_end,
                    message_ko: format!("문장 부호 '{next_ch}' 앞에 불필요한 공백이 있습니다."),
                    explanation_ko: "마침표와 쉼표는 앞말에 붙여 씁니다.".to_string(),
                    replacements: vec![(format!("'{next_ch}' 붙여 쓰기"), next_ch.to_string())],
                });
                i += 2;
                continue;
            }
        }

        i += 1;
    }
}

/// Deterministic 64-bit FNV-1a hash for incremental paragraph lint caching.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
