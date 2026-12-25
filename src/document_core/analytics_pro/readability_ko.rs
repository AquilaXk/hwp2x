//! Bilingual Korean & English Readability, Stylometry & Manuscript Metrics Engine.
//!
//! Computes:
//! - Unicode script inventory (Hangul syllables/Jamo, Hanja/CJK, Latin, digits, punctuation)
//! - Authentic Korean 200-character manuscript paper (`200자 원고지 매수`) accounting as well as
//!   editorial quick estimates and standard A4 page projections
//! - Korean eojeol (`어절`), estimated morpheme density, sentence length distribution (min/max/mean/
//!   median/std-dev/P90/P95/histogram), and long-sentence diagnostics
//! - Korean stylometry: Sino-Korean/Hanja density, loanword (`외래어`) ratio, passive & double-passive
//!   (`~되다`/`~되어지다`/`~에 의해`) rate, heavy nominalization (`~적`/`~화`/`~성`) rate, bureaucratic
//!   translationese diagnostics with plain-Korean suggestions, honorific register detection, clarity
//!   score (`0..100`), and Korean readability index + grade level
//! - English readability metrics: Flesch Reading Ease, Flesch-Kincaid Grade Level, Coleman-Liau
//!   Index, Automated Readability Index (ARI), Gunning Fog Index, SMOG Grade, and consensus grade
//! - Bilingual reading, speaking, and skimming time estimation (CPM for Korean, WPM for English)
//! - Lexical diversity & vocabulary richness: Type-Token Ratio (TTR), Root-TTR (Guiraud's R),
//!   Herdan's C, Moving-Average TTR (MATTR-50), and bidirectional MTLD (Measure of Textual Lexical
//!   Diversity, McCarthy & Jarvis 2010).

use crate::model::{Document, InlineControl, Paragraph};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ============================================================================
// Configuration & Enumerations
// ============================================================================

/// High-level Unicode script category used for character inventory & bilingual routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScriptKind {
    HangulSyllable,
    HangulJamo,
    Hanja,
    Latin,
    Digit,
    Punctuation,
    Whitespace,
    Symbol,
    Other,
}

/// Detected dominant language profile of a document or text span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LanguageProfile {
    Korean,
    English,
    Bilingual,
    #[default]
    Empty,
}

/// Korean readability grade band calibrated from sentence complexity, Sino-Korean/Hanja density,
/// passive/nominalization load, and eojeol length.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum KoreanReadingLevel {
    Elementary,
    MiddleSchool,
    #[default]
    HighSchool,
    University,
    Specialist,
}

impl KoreanReadingLevel {
    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::Elementary => "초등 수준 (매우 쉬움)",
            Self::MiddleSchool => "중등 수준 (쉬움)",
            Self::HighSchool => "고등/일반 수준 (보통)",
            Self::University => "대학/실무 수준 (어려움)",
            Self::Specialist => "전문/학술 수준 (매우 어려움)",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Elementary => "Elementary (Very Easy)",
            Self::MiddleSchool => "Middle School (Easy)",
            Self::HighSchool => "High School / General (Standard)",
            Self::University => "University / Professional (Difficult)",
            Self::Specialist => "Specialist / Academic (Very Difficult)",
        }
    }
}

/// Detected Korean speech/register style (`문체`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HonorificRegister {
    /// Formal declarative (`~합니다`, `~습니다`, `~입니까`).
    FormalHapsyo,
    /// Polite informal (`~해요`, `~예요`, `~어요`).
    PoliteHaeyo,
    /// Plain written/academic (`~다`, `~한다`, `~이다`).
    PlainHaera,
    /// Impersonal bullet/public-document nominal ending (`~함`, `~임`, `~됨`, `~요망`).
    ImpersonalNominal,
    /// Mixed registers across sentences.
    Mixed,
    /// Not applicable (e.g., English-only or empty text).
    #[default]
    Unknown,
}

impl HonorificRegister {
    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::FormalHapsyo => "합쇼체 (~습니다/합니다)",
            Self::PoliteHaeyo => "해요체 (~해요/예요)",
            Self::PlainHaera => "해라체/평서체 (~다/한다)",
            Self::ImpersonalNominal => "개조식/명사형 종결 (~함/임/됨)",
            Self::Mixed => "혼합 문체",
            Self::Unknown => "판별 불가",
        }
    }
}

/// Configuration knobs for [`analyze_document_readability`] and [`analyze_text_readability`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadabilityConfig {
    /// Columns per line on Korean manuscript paper (`원고지`, standard = 20).
    pub manuscript_cols_per_line: usize,
    /// Lines per page on Korean manuscript paper (`원고지`, standard = 10 -> 200 cells/page).
    pub manuscript_lines_per_page: usize,
    /// Korean silent reading speed in characters per minute (non-whitespace; typical adult = 500).
    pub korean_reading_cpm: f64,
    /// Korean oral speaking speed in characters per minute (typical presentation = 320).
    pub korean_speaking_cpm: f64,
    /// English silent reading speed in words per minute (typical adult = 238).
    pub english_reading_wpm: f64,
    /// English oral speaking speed in words per minute (typical presentation = 150).
    pub english_speaking_wpm: f64,
    /// Korean eojeol count above which a sentence is flagged as overly long.
    pub long_sentence_eojeol_threshold: usize,
    /// English word count above which a sentence is flagged as overly long.
    pub long_sentence_word_threshold: usize,
    /// Character count above which a sentence is flagged as overly long regardless of language.
    pub long_sentence_char_threshold: usize,
    /// TTR stability threshold for MTLD factor calculation (standard McCarthy & Jarvis = 0.72).
    pub mtld_ttr_threshold: f64,
    /// Moving window size for MATTR lexical diversity (default = 50).
    pub mattr_window_size: usize,
    /// Whether to include text inside table cells.
    pub include_tables: bool,
    /// Whether to include text inside headers and footers.
    pub include_headers_footers: bool,
    /// Whether to include footnote and endnote body paragraphs.
    pub include_footnotes: bool,
    /// Maximum number of top content terms returned in vocabulary richness summary.
    pub top_terms_limit: usize,
}

impl Default for ReadabilityConfig {
    fn default() -> Self {
        Self {
            manuscript_cols_per_line: 20,
            manuscript_lines_per_page: 10,
            korean_reading_cpm: 500.0,
            korean_speaking_cpm: 320.0,
            english_reading_wpm: 238.0,
            english_speaking_wpm: 150.0,
            long_sentence_eojeol_threshold: 22,
            long_sentence_word_threshold: 28,
            long_sentence_char_threshold: 110,
            mtld_ttr_threshold: 0.72,
            mattr_window_size: 50,
            include_tables: true,
            include_headers_footers: false,
            include_footnotes: true,
            top_terms_limit: 20,
        }
    }
}

// ============================================================================
// Report Structures
// ============================================================================

/// Detailed Unicode character inventory across scripts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterInventory {
    pub total_chars: usize,
    pub chars_no_spaces: usize,
    pub hangul_syllables: usize,
    pub hangul_jamo: usize,
    pub hanja_chars: usize,
    pub latin_letters: usize,
    pub digits: usize,
    pub punctuation: usize,
    pub whitespace: usize,
    pub symbols: usize,
    pub other: usize,
    /// Fraction of non-whitespace characters that are Hangul syllables or Jamo.
    pub hangul_ratio: f64,
    /// Fraction of non-whitespace characters that are Hanja (CJK Unified Ideographs).
    pub hanja_ratio: f64,
    /// Fraction of non-whitespace characters that are Latin letters.
    pub latin_ratio: f64,
    /// Fraction of non-whitespace characters that are digits.
    pub digit_ratio: f64,
}

/// Korean 200-char manuscript paper (`원고지`) & editorial volume metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManuscriptMetrics {
    /// Cells per manuscript page (`cols * lines`, standard = 200).
    pub cells_per_page: usize,
    /// Authentic `200자 원고지` cell count including paragraph indentation, paired ASCII letters/digits,
    /// and line-end padding on paragraph breaks.
    pub manuscript_cells_exact: usize,
    /// Exact `200자 원고지` pages (`manuscript_cells_exact / cells_per_page`).
    pub manuscript_pages_200: f64,
    /// Ceiling of exact `200자 원고지` pages.
    pub manuscript_pages_200_ceil: usize,
    /// Simple editorial estimate (`total_chars / 200.0`).
    pub manuscript_pages_200_simple: f64,
    /// Estimated standard A4 pages (Korean/bilingual editorial baseline: 1,800 chars/page).
    pub a4_pages_estimated: f64,
    /// Space-delimited Korean eojeol (`어절`) count.
    pub eojeol_count: usize,
    /// Space-delimited English/Latin word count.
    pub english_word_count: usize,
    /// Total whitespace-delimited word/eojeol tokens.
    pub total_word_units: usize,
    /// Estimated Korean morphemes (Hangul syllables + josa/eomi heuristic).
    pub estimated_korean_morphemes: usize,
    /// Average characters per eojeol (for Korean tokens).
    pub avg_chars_per_eojeol: f64,
}

/// Diagnostic record for an overly long or structurally dense sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentenceDiagnostic {
    pub section_idx: usize,
    pub paragraph_idx: usize,
    pub sentence_idx: usize,
    pub char_len: usize,
    pub word_len: usize,
    pub preview: String,
    pub reason: String,
}

/// Statistical distribution of sentence lengths and paragraph density.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentenceLengthStats {
    pub sentence_count: usize,
    pub paragraph_count: usize,
    pub non_empty_paragraph_count: usize,
    pub min_chars: usize,
    pub max_chars: usize,
    pub mean_chars: f64,
    pub median_chars: f64,
    pub std_dev_chars: f64,
    pub p90_chars: f64,
    pub p95_chars: f64,
    pub min_words: usize,
    pub max_words: usize,
    pub mean_words: f64,
    pub median_words: f64,
    pub std_dev_words: f64,
    pub avg_sentences_per_paragraph: f64,
    pub avg_chars_per_paragraph: f64,
    /// Character-length histogram keyed by readable range label.
    pub length_histogram: BTreeMap<String, usize>,
    /// Sentences exceeding configured readability length thresholds.
    pub long_sentences: Vec<SentenceDiagnostic>,
}

/// Specific Korean stylometry finding (passive, double-passive, nominalization, or bureaucratic jargon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StylometryHit {
    pub category: String,
    pub matched_expression: String,
    pub suggestion: String,
    pub section_idx: usize,
    pub paragraph_idx: usize,
    pub context_snippet: String,
}

/// Deep Korean stylometry and clarity metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KoreanStylometry {
    /// Ratio of Hanja characters to total Korean + Hanja characters.
    pub hanja_density: f64,
    /// Estimated ratio of Sino-Korean (`한자어`) tokens among Korean tokens.
    pub sino_korean_ratio: f64,
    /// Estimated ratio of loanwords (`외래어` & embedded Latin technical terms) among content tokens.
    pub loanword_ratio: f64,
    /// Estimated ratio of native Korean (`고유어`) tokens (`1 - sino - loanword`, clamped).
    pub native_korean_ratio: f64,
    /// Count of passive/translationese constructions (`~되다`, `~되어지다`, `~에 의해`, etc.).
    pub passive_expression_count: usize,
    /// Count of double-passive errors (`~되어지다`, `~여지다`, `~불려지다`, `~보여지다`).
    pub double_passive_count: usize,
    /// Passive constructions per sentence.
    pub passive_per_sentence: f64,
    /// Count of heavy nominalization tokens (`~적`, `~화`, `~성`).
    pub nominalization_count: usize,
    /// Ratio of nominalization tokens to Korean eojeols.
    pub nominalization_ratio: f64,
    /// Count of bureaucratic/translationese expressions detected.
    pub bureaucratic_jargon_count: usize,
    /// Detailed hits with plain-Korean rewrite suggestions.
    pub hits: Vec<StylometryHit>,
    /// Dominant Korean speech/register style (`문체`).
    pub honorific_register: HonorificRegister,
    /// Breakdown of detected sentence-ending registers.
    pub register_counts: BTreeMap<String, usize>,
    /// Writing clarity score (`0.0..=100.0`, higher = clearer, active, direct Korean).
    pub clarity_score: f64,
    /// Korean readability index (`0.0..=100.0`, higher = easier to read).
    pub korean_readability_index: f64,
    /// Mapped Korean reading level band.
    pub grade_level: KoreanReadingLevel,
}

/// Standard English readability formulas.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnglishReadability {
    pub word_count: usize,
    pub sentence_count: usize,
    pub syllable_count: usize,
    /// Words with 3+ syllables (excluding simple suffixes for Fog/SMOG).
    pub complex_word_count: usize,
    pub letter_digit_count: usize,
    pub avg_syllables_per_word: f64,
    pub avg_words_per_sentence: f64,
    /// Flesch Reading Ease (`0..=100` typical; higher = easier).
    pub flesch_reading_ease: f64,
    /// Flesch-Kincaid Grade Level (U.S. school grade).
    pub flesch_kincaid_grade: f64,
    /// Coleman-Liau Index (character-based U.S. grade level).
    pub coleman_liau_index: f64,
    /// Automated Readability Index (ARI).
    pub automated_readability_index: f64,
    /// Gunning Fog Index.
    pub gunning_fog_index: f64,
    /// SMOG Grade Level.
    pub smog_grade: f64,
    /// Mean consensus grade across FK Grade, Coleman-Liau, and ARI.
    pub consensus_grade: f64,
}

/// Bilingual reading, speaking, and skimming duration estimates.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadingTimeEstimate {
    pub reading_seconds_silent: f64,
    pub reading_minutes_silent: f64,
    pub speaking_seconds: f64,
    pub speaking_minutes: f64,
    pub skimming_seconds: f64,
    pub skimming_minutes: f64,
    pub korean_cpm_used: f64,
    pub english_wpm_used: f64,
    pub formatted_reading_time: String,
    pub formatted_speaking_time: String,
}

/// Lexical diversity and vocabulary richness metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VocabularyRichness {
    pub total_tokens: usize,
    pub unique_types: usize,
    /// Words appearing exactly once in the document.
    pub hapax_legomena: usize,
    pub hapax_ratio: f64,
    /// Classic Type-Token Ratio (`unique_types / total_tokens`).
    pub type_token_ratio: f64,
    /// Guiraud's Root-TTR (`unique_types / sqrt(total_tokens)`).
    pub root_ttr: f64,
    /// Herdan's C (`ln(unique) / ln(total)`).
    pub herdan_c: f64,
    /// Moving-Average TTR over configured sliding window (length-invariant).
    pub mattr: f64,
    /// Forward MTLD factor score.
    pub mtld_forward: f64,
    /// Backward MTLD factor score.
    pub mtld_backward: f64,
    /// Bidirectional MTLD (average of forward and backward MTLD; higher = richer vocabulary).
    pub mtld: f64,
    /// Most frequent normalized content terms (`(term, count)`).
    pub top_terms: Vec<(String, usize)>,
}

/// Complete bilingual readability, stylometry & manuscript metrics report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadabilityReport {
    pub language_profile: LanguageProfile,
    pub characters: CharacterInventory,
    pub manuscript: ManuscriptMetrics,
    pub sentences: SentenceLengthStats,
    pub korean_stylometry: KoreanStylometry,
    pub english_readability: EnglishReadability,
    pub reading_time: ReadingTimeEstimate,
    pub vocabulary: VocabularyRichness,
    /// Unified overall readability score (`0.0..=100.0`), weighted by detected language mix.
    pub overall_readability_score: f64,
    /// Actionable bilingual editorial recommendations.
    pub recommendations: Vec<String>,
}

// ============================================================================
// Internal Paragraph Span Representation
// ============================================================================

#[derive(Debug, Clone)]
struct LocatedParagraph {
    section_idx: usize,
    paragraph_idx: usize,
    text: String,
}

// ============================================================================
// Public Entry Points
// ============================================================================

/// Analyzes readability, Korean stylometry, 200-char manuscript metrics, English grade indices,
/// reading/speaking time, and MTLD vocabulary richness across a [`Document`].
pub fn analyze_document_readability(
    doc: &Document,
    config: &ReadabilityConfig,
) -> ReadabilityReport {
    let located = collect_document_paragraphs(doc, config);
    analyze_located_paragraphs(&located, config)
}

/// Analyzes raw plain text (splitting paragraphs on newlines) with the full readability engine.
pub fn analyze_text_readability(text: &str, config: &ReadabilityConfig) -> ReadabilityReport {
    let located: Vec<LocatedParagraph> = text
        .lines()
        .enumerate()
        .map(|(idx, line)| LocatedParagraph {
            section_idx: 0,
            paragraph_idx: idx,
            text: line.trim().to_string(),
        })
        .collect();
    analyze_located_paragraphs(&located, config)
}

fn collect_document_paragraphs(
    doc: &Document,
    config: &ReadabilityConfig,
) -> Vec<LocatedParagraph> {
    let mut out = Vec::new();
    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        if config.include_headers_footers {
            for hdr in &sec.headers {
                for (p_idx, p) in hdr.paragraphs.iter().enumerate() {
                    collect_paragraph_recursive(p, sec_idx, p_idx, config, &mut out);
                }
            }
            for ftr in &sec.footers {
                for (p_idx, p) in ftr.paragraphs.iter().enumerate() {
                    collect_paragraph_recursive(p, sec_idx, p_idx, config, &mut out);
                }
            }
        }
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            collect_paragraph_recursive(p, sec_idx, p_idx, config, &mut out);
        }
    }
    out
}

fn collect_paragraph_recursive(
    p: &Paragraph,
    sec_idx: usize,
    para_idx: usize,
    config: &ReadabilityConfig,
    out: &mut Vec<LocatedParagraph>,
) {
    let mut direct_text = String::new();
    let mut nested_paragraphs: Vec<&Paragraph> = Vec::new();

    for run in &p.runs {
        if !run.text.is_empty() {
            direct_text.push_str(&run.text);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) => {
                    if !f.text.is_empty() {
                        direct_text.push_str(&f.text);
                    }
                }
                InlineControl::Tab => direct_text.push(' '),
                InlineControl::LineBreak => direct_text.push('\n'),
                InlineControl::Table(tbl) if config.include_tables => {
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            for cp in &cell.paragraphs {
                                nested_paragraphs.push(cp);
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for cp in &tb.paragraphs {
                        nested_paragraphs.push(cp);
                    }
                }
                InlineControl::Shape(sh) => {
                    for cp in &sh.paragraphs {
                        nested_paragraphs.push(cp);
                    }
                }
                InlineControl::Footnote(fn_obj) if config.include_footnotes => {
                    for cp in &fn_obj.paragraphs {
                        nested_paragraphs.push(cp);
                    }
                }
                _ => {}
            }
        }
    }

    out.push(LocatedParagraph {
        section_idx: sec_idx,
        paragraph_idx: para_idx,
        text: direct_text,
    });

    for np in nested_paragraphs {
        collect_paragraph_recursive(np, sec_idx, para_idx, config, out);
    }
}

fn analyze_located_paragraphs(
    paragraphs: &[LocatedParagraph],
    config: &ReadabilityConfig,
) -> ReadabilityReport {
    let non_empty: Vec<&LocatedParagraph> = paragraphs
        .iter()
        .filter(|p| !p.text.trim().is_empty())
        .collect();

    if non_empty.is_empty() {
        return ReadabilityReport {
            language_profile: LanguageProfile::Empty,
            manuscript: ManuscriptMetrics {
                cells_per_page: config
                    .manuscript_cols_per_line
                    .saturating_mul(config.manuscript_lines_per_page)
                    .max(1),
                ..ManuscriptMetrics::default()
            },
            sentences: SentenceLengthStats {
                paragraph_count: paragraphs.len(),
                ..SentenceLengthStats::default()
            },
            reading_time: ReadingTimeEstimate {
                korean_cpm_used: config.korean_reading_cpm,
                english_wpm_used: config.english_reading_wpm,
                formatted_reading_time: "0s".to_string(),
                formatted_speaking_time: "0s".to_string(),
                ..ReadingTimeEstimate::default()
            },
            ..ReadabilityReport::default()
        };
    }

    let joined_text: String = non_empty
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let characters = compute_character_inventory(&joined_text);
    let language_profile = classify_language_profile(&characters);

    let para_slices: Vec<&str> = non_empty.iter().map(|p| p.text.as_str()).collect();
    let manuscript = compute_manuscript_metrics(
        &para_slices,
        config.manuscript_cols_per_line.max(1),
        config.manuscript_lines_per_page.max(1),
        &characters,
    );

    let (sentences, sentence_records) = compute_sentence_stats(paragraphs, non_empty.len(), config);

    let korean_stylometry =
        compute_korean_stylometry(&non_empty, &sentence_records, &characters, &manuscript);

    let english_readability = compute_english_readability(&sentence_records);

    let reading_time = compute_reading_time(&characters, &manuscript, config);

    let vocabulary = compute_vocabulary_richness(
        &joined_text,
        config.mtld_ttr_threshold,
        config.mattr_window_size,
        config.top_terms_limit,
    );

    let overall_readability_score = compute_overall_readability_score(
        language_profile,
        &characters,
        &korean_stylometry,
        &english_readability,
    );

    let recommendations = build_recommendations(
        language_profile,
        &sentences,
        &korean_stylometry,
        &english_readability,
        &vocabulary,
        config,
    );

    ReadabilityReport {
        language_profile,
        characters,
        manuscript,
        sentences,
        korean_stylometry,
        english_readability,
        reading_time,
        vocabulary,
        overall_readability_score,
        recommendations,
    }
}

// ============================================================================
// Character Classification & Inventory
// ============================================================================

/// Classifies a Unicode scalar into [`ScriptKind`].
pub fn classify_script(ch: char) -> ScriptKind {
    let cp = ch as u32;
    if ch.is_whitespace() {
        return ScriptKind::Whitespace;
    }
    if (0xAC00..=0xD7A3).contains(&cp) {
        return ScriptKind::HangulSyllable;
    }
    if (0x1100..=0x11FF).contains(&cp)
        || (0x3130..=0x318F).contains(&cp)
        || (0xA960..=0xA97F).contains(&cp)
        || (0xD7B0..=0xD7FF).contains(&cp)
    {
        return ScriptKind::HangulJamo;
    }
    if (0x4E00..=0x9FFF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x20000..=0x2A6DF).contains(&cp)
    {
        return ScriptKind::Hanja;
    }
    if ch.is_ascii_alphabetic() || (0x00C0..=0x024F).contains(&cp) {
        return ScriptKind::Latin;
    }
    if ch.is_ascii_digit() || (0xFF10..=0xFF19).contains(&cp) {
        return ScriptKind::Digit;
    }
    if ch.is_ascii_punctuation()
        || (0x2000..=0x206F).contains(&cp)
        || (0x3000..=0x303F).contains(&cp)
        || (0xFF01..=0xFF0F).contains(&cp)
        || (0xFF1A..=0xFF20).contains(&cp)
        || (0xFF3B..=0xFF40).contains(&cp)
        || (0xFF5B..=0xFF65).contains(&cp)
    {
        return ScriptKind::Punctuation;
    }
    if (0x2190..=0x27BF).contains(&cp) || (0x25A0..=0x25FF).contains(&cp) {
        return ScriptKind::Symbol;
    }
    ScriptKind::Other
}

/// Decomposes a modern Hangul syllable (`U+AC00..=U+D7A3`) into `(choseong, jungseong, jongseong)`
/// indices (`0..19`, `0..21`, `0..28` where `jongseong == 0` means no final consonant / 받침).
pub const fn decompose_hangul_syllable(ch: char) -> Option<(u8, u8, u8)> {
    let cp = ch as u32;
    if cp < 0xAC00 || cp > 0xD7A3 {
        return None;
    }
    let idx = cp - 0xAC00;
    let cho = (idx / (21 * 28)) as u8;
    let jung = ((idx % (21 * 28)) / 28) as u8;
    let jong = (idx % 28) as u8;
    Some((cho, jung, jong))
}

/// Returns `true` if `ch` is a modern Hangul syllable (`가..힣`).
#[inline]
pub const fn is_hangul_syllable(ch: char) -> bool {
    let cp = ch as u32;
    cp >= 0xAC00 && cp <= 0xD7A3
}

/// Returns `true` if `ch` is a Hanja (CJK Unified Ideograph).
#[inline]
pub const fn is_hanja(ch: char) -> bool {
    let cp = ch as u32;
    (cp >= 0x4E00 && cp <= 0x9FFF)
        || (cp >= 0x3400 && cp <= 0x4DBF)
        || (cp >= 0xF900 && cp <= 0xFAFF)
}

fn compute_character_inventory(text: &str) -> CharacterInventory {
    let mut inv = CharacterInventory::default();
    for ch in text.chars() {
        inv.total_chars += 1;
        match classify_script(ch) {
            ScriptKind::HangulSyllable => inv.hangul_syllables += 1,
            ScriptKind::HangulJamo => inv.hangul_jamo += 1,
            ScriptKind::Hanja => inv.hanja_chars += 1,
            ScriptKind::Latin => inv.latin_letters += 1,
            ScriptKind::Digit => inv.digits += 1,
            ScriptKind::Punctuation => inv.punctuation += 1,
            ScriptKind::Whitespace => inv.whitespace += 1,
            ScriptKind::Symbol => inv.symbols += 1,
            ScriptKind::Other => inv.other += 1,
        }
    }
    inv.chars_no_spaces = inv.total_chars.saturating_sub(inv.whitespace);
    if inv.chars_no_spaces > 0 {
        let denom = inv.chars_no_spaces as f64;
        inv.hangul_ratio = round4((inv.hangul_syllables + inv.hangul_jamo) as f64 / denom);
        inv.hanja_ratio = round4(inv.hanja_chars as f64 / denom);
        inv.latin_ratio = round4(inv.latin_letters as f64 / denom);
        inv.digit_ratio = round4(inv.digits as f64 / denom);
    }
    inv
}

fn classify_language_profile(inv: &CharacterInventory) -> LanguageProfile {
    let ko = inv.hangul_syllables + inv.hangul_jamo + inv.hanja_chars;
    let en = inv.latin_letters;
    let total_alpha = ko + en;
    if total_alpha == 0 {
        return LanguageProfile::Empty;
    }
    let ko_share = ko as f64 / total_alpha as f64;
    if ko_share >= 0.78 {
        LanguageProfile::Korean
    } else if ko_share <= 0.15 {
        LanguageProfile::English
    } else {
        LanguageProfile::Bilingual
    }
}

// ============================================================================
// Korean 200-Character Manuscript Paper (`200자 원고지`) Calculation
// ============================================================================

/// Computes authentic Korean `200자 원고지` cell count and manuscript volume metrics.
///
/// Standard Korean manuscript rules (`원고지 작성법`):
/// 1. Each paragraph begins with a 1-cell indentation (`들여쓰기`).
/// 2. Fullwidth characters (Hangul, Hanja, fullwidth symbols) occupy 1 cell each.
/// 3. Consecutive halfwidth ASCII alphanumeric characters (`a-z`, `A-Z`, `0-9`) are packed 2 per cell.
/// 4. Spaces occupy 1 cell (consecutive spaces collapse to 1 cell; leading space at line wrap is dropped).
/// 5. Closing punctuation (`.`, `,`, `!`, `?`, `)`, `]`, `”`, `’`) at column 0 of a new line shares the
///    preceding line's margin rather than consuming a fresh line cell.
/// 6. A paragraph break pads out the remainder of the current 20-cell row.
pub fn compute_manuscript_cells_200(paragraphs: &[&str], cols_per_line: usize) -> usize {
    let cols = cols_per_line.max(1);
    let mut total_cells = 0usize;

    for raw_para in paragraphs {
        let trimmed = raw_para.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Track current column within the manuscript line (`0..cols`).
        let mut col = 1usize; // 1-cell paragraph indentation
        let mut halfwidth_pending = false;
        let mut prev_space = false;

        for ch in trimmed.chars() {
            if ch == '\n' || ch == '\r' {
                if halfwidth_pending {
                    col += 1;
                    halfwidth_pending = false;
                }
                let rem = col % cols;
                total_cells += if rem == 0 && col > 0 {
                    col
                } else {
                    col + (cols - rem)
                };
                col = 1; // next sub-line indent
                prev_space = false;
                continue;
            }

            if ch.is_whitespace() {
                if halfwidth_pending {
                    col += 1;
                    halfwidth_pending = false;
                }
                if !prev_space {
                    // Drop space if it falls exactly on line start
                    if !col.is_multiple_of(cols) {
                        col += 1;
                    }
                    prev_space = true;
                }
                continue;
            }
            prev_space = false;

            let is_halfwidth_alnum = ch.is_ascii_alphanumeric();
            if is_halfwidth_alnum {
                if halfwidth_pending {
                    col += 1;
                    halfwidth_pending = false;
                } else {
                    halfwidth_pending = true;
                }
                continue;
            }

            if halfwidth_pending {
                col += 1;
                halfwidth_pending = false;
            }

            // Kinsoku-like line-start punctuation sharing rule on manuscript paper
            let is_closing_punct = matches!(
                ch,
                '.' | ',' | '!' | '?' | ')' | ']' | '}' | '”' | '’' | '。' | '、' | '」' | '』'
            );
            if is_closing_punct && col > 0 && col.is_multiple_of(cols) {
                // Placed in the margin of the previous line; does not consume a cell on the next line.
                continue;
            }
            col += 1;
        }

        if halfwidth_pending {
            col += 1;
        }

        // Pad paragraph to full manuscript line boundary
        let lines_used = col.div_ceil(cols);
        total_cells += lines_used * cols;
    }

    total_cells
}

fn compute_manuscript_metrics(
    paragraphs: &[&str],
    cols_per_line: usize,
    lines_per_page: usize,
    characters: &CharacterInventory,
) -> ManuscriptMetrics {
    let cells_per_page = cols_per_line.saturating_mul(lines_per_page).max(1);
    let exact_cells = compute_manuscript_cells_200(paragraphs, cols_per_line);

    let mut eojeol_count = 0usize;
    let mut english_word_count = 0usize;
    let mut total_word_units = 0usize;
    let mut korean_eojeol_chars = 0usize;
    let mut estimated_morphemes = 0usize;

    for para in paragraphs {
        for raw_tok in para.split_whitespace() {
            let trimmed = raw_tok.trim_matches(|c: char| {
                c.is_ascii_punctuation()
                    || matches!(c, '“' | '”' | '‘' | '’' | '「' | '」' | '《' | '》' | '·')
            });
            if trimmed.is_empty() {
                continue;
            }
            total_word_units += 1;
            let has_ko = trimmed
                .chars()
                .any(|c| is_hangul_syllable(c) || is_hanja(c));
            let has_en = trimmed.chars().any(|c| c.is_ascii_alphabetic());

            if has_ko {
                eojeol_count += 1;
                let char_len = trimmed.chars().count();
                korean_eojeol_chars += char_len;
                // Empirical Korean morpheme-per-eojeol model:
                // 1-2 syllables ~ 1.2 morphemes, 3-4 syllables ~ 2.1, 5+ ~ 2.8+
                estimated_morphemes += match char_len {
                    0 => 0,
                    1 => 1,
                    2..=3 => 2,
                    4..=5 => 3,
                    n => 3 + (n - 5) / 2,
                };
            } else if has_en {
                english_word_count += 1;
            }
        }
    }

    let pages_exact = exact_cells as f64 / cells_per_page as f64;
    let pages_simple = characters.total_chars as f64 / cells_per_page as f64;
    let a4_est = characters.total_chars as f64 / 1800.0;
    let avg_eojeol = if eojeol_count > 0 {
        korean_eojeol_chars as f64 / eojeol_count as f64
    } else {
        0.0
    };

    ManuscriptMetrics {
        cells_per_page,
        manuscript_cells_exact: exact_cells,
        manuscript_pages_200: round2(pages_exact),
        manuscript_pages_200_ceil: exact_cells.div_ceil(cells_per_page),
        manuscript_pages_200_simple: round2(pages_simple),
        a4_pages_estimated: round2(a4_est),
        eojeol_count,
        english_word_count,
        total_word_units,
        estimated_korean_morphemes: estimated_morphemes,
        avg_chars_per_eojeol: round2(avg_eojeol),
    }
}

// ============================================================================
// Bilingual Sentence Splitting & Length Distribution
// ============================================================================

#[derive(Debug, Clone)]
struct SentenceRecord {
    section_idx: usize,
    paragraph_idx: usize,
    sentence_idx: usize,
    text: String,
    char_len: usize,
    word_len: usize,
    eojeol_len: usize,
    english_word_len: usize,
}

const ENGLISH_ABBREVS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "vs", "etc", "fig", "eq", "no", "vol", "pp", "ch",
    "sec", "st", "inc", "ltd", "corp", "co", "dept", "est", "approx", "e.g", "i.e", "u.s", "u.k",
    "ph.d",
];

/// Splits bilingual Korean & English text into sentences while respecting abbreviations (`Dr.`,
/// `Fig.`, `e.g.`), decimal numbers (`3.14`), ellipsis (`...`), and Korean/CJK full stops (`。`).
pub fn split_sentences_bilingual(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }

    let mut sentences = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;

    while i < n {
        let ch = chars[i];
        let is_ender = matches!(ch, '.' | '!' | '?' | '。' | '！' | '？');

        if is_ender {
            // Skip consecutive enders (e.g., `...`, `?!`, `!!`)
            let mut end = i;
            while end + 1 < n && matches!(chars[end + 1], '.' | '!' | '?' | '。' | '！' | '？') {
                end += 1;
            }
            // Include trailing closing quotes/brackets immediately attached
            while end + 1 < n
                && matches!(
                    chars[end + 1],
                    '"' | '\'' | '”' | '’' | ')' | ']' | '」' | '』'
                )
            {
                end += 1;
            }

            let is_single_dot = ch == '.' && end == i;
            let mut should_split = true;

            if is_single_dot {
                // Decimal or section number like `3.14` or `1.2`
                let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
                let next_digit = i + 1 < n && chars[i + 1].is_ascii_digit();
                if prev_digit && next_digit {
                    should_split = false;
                }

                // Numbered list prefix at sentence start like `1. 서론` or `가. 개요`
                if should_split && i > start && i - start <= 3 {
                    let prefix: String = chars[start..i].iter().collect();
                    let ptrim = prefix.trim();
                    let is_list_marker = !ptrim.is_empty()
                        && (ptrim.chars().all(|c| c.is_ascii_digit())
                            || (ptrim.chars().count() == 1
                                && ptrim
                                    .chars()
                                    .all(|c| is_hangul_syllable(c) || c.is_ascii_alphabetic())));
                    if is_list_marker {
                        should_split = false;
                    }
                }

                // Known English abbreviations like `Dr.`, `Fig.`, `e.g.`
                if should_split && i > start {
                    let mut w_start = i;
                    while w_start > start
                        && (chars[w_start - 1].is_ascii_alphabetic() || chars[w_start - 1] == '.')
                    {
                        w_start -= 1;
                    }
                    let word: String = chars[w_start..i].iter().collect();
                    let lower = word.to_ascii_lowercase();
                    if ENGLISH_ABBREVS.contains(&lower.as_str()) {
                        should_split = false;
                    }
                }

                // Domain names / file extensions like `example.com` or `report.hwpx`
                if should_split
                    && i > 0
                    && i + 1 < n
                    && chars[i - 1].is_ascii_alphanumeric()
                    && chars[i + 1].is_ascii_lowercase()
                {
                    should_split = false;
                }
            }

            if should_split {
                let seg: String = chars[start..=end].iter().collect();
                let trimmed = seg.trim();
                if !trimmed.is_empty() {
                    sentences.push(trimmed.to_string());
                }
                start = end + 1;
                i = end + 1;
                continue;
            }
            i = end + 1;
            continue;
        }

        if ch == '\n' {
            let seg: String = chars[start..i].iter().collect();
            let trimmed = seg.trim();
            if !trimmed.is_empty() {
                sentences.push(trimmed.to_string());
            }
            start = i + 1;
        }
        i += 1;
    }

    if start < n {
        let seg: String = chars[start..n].iter().collect();
        let trimmed = seg.trim();
        if !trimmed.is_empty() {
            sentences.push(trimmed.to_string());
        }
    }

    sentences
}

fn compute_sentence_stats(
    all_paragraphs: &[LocatedParagraph],
    non_empty_para_count: usize,
    config: &ReadabilityConfig,
) -> (SentenceLengthStats, Vec<SentenceRecord>) {
    let mut records = Vec::new();
    let mut global_sent_idx = 0usize;

    for lp in all_paragraphs {
        if lp.text.trim().is_empty() {
            continue;
        }
        for s in split_sentences_bilingual(&lp.text) {
            let char_len = s.chars().filter(|c| !c.is_whitespace()).count();
            let mut word_len = 0usize;
            let mut eojeol_len = 0usize;
            let mut en_len = 0usize;
            for tok in s.split_whitespace() {
                word_len += 1;
                if tok.chars().any(|c| is_hangul_syllable(c) || is_hanja(c)) {
                    eojeol_len += 1;
                } else if tok.chars().any(|c| c.is_ascii_alphabetic()) {
                    en_len += 1;
                }
            }
            records.push(SentenceRecord {
                section_idx: lp.section_idx,
                paragraph_idx: lp.paragraph_idx,
                sentence_idx: global_sent_idx,
                text: s,
                char_len,
                word_len,
                eojeol_len,
                english_word_len: en_len,
            });
            global_sent_idx += 1;
        }
    }

    let mut stats = SentenceLengthStats {
        sentence_count: records.len(),
        paragraph_count: all_paragraphs.len(),
        non_empty_paragraph_count: non_empty_para_count,
        ..SentenceLengthStats::default()
    };

    if records.is_empty() {
        return (stats, records);
    }

    let mut char_lens: Vec<usize> = records.iter().map(|r| r.char_len).collect();
    let mut word_lens: Vec<usize> = records.iter().map(|r| r.word_len).collect();
    char_lens.sort_unstable();
    word_lens.sort_unstable();

    let n = records.len() as f64;
    let sum_chars: usize = char_lens.iter().sum();
    let sum_words: usize = word_lens.iter().sum();

    let mean_chars = sum_chars as f64 / n;
    let mean_words = sum_words as f64 / n;

    let var_chars = char_lens
        .iter()
        .map(|&v| {
            let d = v as f64 - mean_chars;
            d * d
        })
        .sum::<f64>()
        / n;
    let var_words = word_lens
        .iter()
        .map(|&v| {
            let d = v as f64 - mean_words;
            d * d
        })
        .sum::<f64>()
        / n;

    stats.min_chars = char_lens[0];
    stats.max_chars = char_lens[char_lens.len() - 1];
    stats.mean_chars = round2(mean_chars);
    stats.median_chars = round2(percentile_sorted(&char_lens, 0.50));
    stats.std_dev_chars = round2(var_chars.sqrt());
    stats.p90_chars = round2(percentile_sorted(&char_lens, 0.90));
    stats.p95_chars = round2(percentile_sorted(&char_lens, 0.95));

    stats.min_words = word_lens[0];
    stats.max_words = word_lens[word_lens.len() - 1];
    stats.mean_words = round2(mean_words);
    stats.median_words = round2(percentile_sorted(&word_lens, 0.50));
    stats.std_dev_words = round2(var_words.sqrt());

    if non_empty_para_count > 0 {
        stats.avg_sentences_per_paragraph = round2(n / non_empty_para_count as f64);
        stats.avg_chars_per_paragraph = round2(sum_chars as f64 / non_empty_para_count as f64);
    }

    // Build deterministic character-length histogram
    let buckets = [
        "01: 0-15 chars",
        "02: 16-30 chars",
        "03: 31-50 chars",
        "04: 51-80 chars",
        "05: 81-120 chars",
        "06: 121+ chars",
    ];
    for b in buckets {
        stats.length_histogram.insert(b.to_string(), 0);
    }
    for r in &records {
        let key = match r.char_len {
            0..=15 => buckets[0],
            16..=30 => buckets[1],
            31..=50 => buckets[2],
            51..=80 => buckets[3],
            81..=120 => buckets[4],
            _ => buckets[5],
        };
        *stats.length_histogram.entry(key.to_string()).or_insert(0) += 1;

        let over_eojeol = r.eojeol_len > config.long_sentence_eojeol_threshold;
        let over_en_words = r.english_word_len > config.long_sentence_word_threshold;
        let over_chars = r.char_len > config.long_sentence_char_threshold;

        if over_eojeol || over_en_words || over_chars {
            let reason = if over_eojeol {
                format!(
                    "어절 수 초과 ({}어절 > 권장 {}어절)",
                    r.eojeol_len, config.long_sentence_eojeol_threshold
                )
            } else if over_en_words {
                format!(
                    "English word count exceeds threshold ({} > {})",
                    r.english_word_len, config.long_sentence_word_threshold
                )
            } else {
                format!(
                    "문장 길이 초과 ({}자 > 권장 {}자)",
                    r.char_len, config.long_sentence_char_threshold
                )
            };
            stats.long_sentences.push(SentenceDiagnostic {
                section_idx: r.section_idx,
                paragraph_idx: r.paragraph_idx,
                sentence_idx: r.sentence_idx,
                char_len: r.char_len,
                word_len: r.word_len,
                preview: truncate_chars(&r.text, 80),
                reason,
            });
        }
    }

    (stats, records)
}

fn percentile_sorted(sorted: &[usize], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0] as f64;
    }
    let idx = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        sorted[lo] as f64
    } else {
        let frac = idx - lo as f64;
        sorted[lo] as f64 * (1.0 - frac) + sorted[hi] as f64 * frac
    }
}

// ============================================================================
// Korean Stylometry, Clarity & Readability Engine
// ============================================================================

/// High-frequency Korean loanword stems (`외래어`) used for loanword density estimation.
const KOREAN_LOANWORD_STEMS: &[&str] = &[
    "시스템",
    "프로세스",
    "데이터",
    "플랫폼",
    "서비스",
    "프로젝트",
    "네트워크",
    "알고리즘",
    "인터페이스",
    "아키텍처",
    "인프라",
    "콘텐츠",
    "컨텐츠",
    "솔루션",
    "매니저",
    "리포트",
    "테스트",
    "모델",
    "엔진",
    "프레임워크",
    "클라우드",
    "소프트웨어",
    "하드웨어",
    "모듈",
    "버전",
    "스펙",
    "가이드",
    "체크",
    "리스크",
    "이슈",
    "커뮤니케이션",
    "피드백",
    "모니터링",
    "파이프라인",
    "컴플라이언스",
    "라이선스",
    "서버",
    "클라이언트",
    "프로토콜",
    "토큰",
    "스토리지",
    "데이터베이스",
    "패키지",
    "바이너리",
    "포맷",
    "렌더링",
    "레이아웃",
    "파싱",
    "파서",
    "컴파일",
    "메모리",
    "스레드",
    "프로파일",
    "대시보드",
    "리소스",
    "트래픽",
    "로그",
    "메트릭",
    "오브젝트",
    "스냅샷",
    "워크플로우",
    "워크플로",
    "디지털",
    "온라인",
    "오프라인",
    "모바일",
    "글로벌",
    "마케팅",
    "비즈니스",
    "전략적",
    "컨설팅",
    "매뉴얼",
    "세미나",
    "컨퍼런스",
    "캠페인",
    "브랜드",
    "디자인",
    "트렌드",
    "패러다임",
    "시너지",
    "거버넌스",
    "밸류",
    "마인드",
    "스탠다드",
    "퀄리티",
    "아이디어",
    "이노베이션",
    "테크",
    "벤치마크",
    "시뮬레이션",
    "카테고리",
    "레벨",
    "포인트",
    "케이스",
    "옵션",
    "패턴",
];

/// High-frequency Sino-Korean administrative/academic root morphemes (`한자어` indicators).
const SINO_KOREAN_ROOTS: &[&str] = &[
    "정책", "계획", "추진", "시행", "검토", "협의", "보고", "결과", "현황", "분석", "평가", "기준",
    "지침", "규정", "법령", "조항", "항목", "대상", "범위", "목적", "배경", "개요", "내용", "방안",
    "대책", "과제", "사업", "예산", "집행", "관리", "운영", "점검", "확인", "승인", "결재", "통보",
    "요청", "제출", "접수", "처리", "완료", "진행", "예정", "필요", "가능", "불가", "적용", "준수",
    "위반", "제재", "개선", "보완", "강화", "확대", "축소", "유지", "변경", "수정", "삭제", "추가",
    "신규", "기존", "표준", "체계", "구조", "절차", "방식", "수준", "효과", "영향", "원인", "문제",
    "해결", "지원", "협력", "연계", "통합", "구축", "개발", "설계", "구현", "검증", "보안", "안전",
    "품질", "성능", "효율", "생산", "경제", "사회", "문화", "교육", "연구", "기술", "산업", "기업",
    "기관", "부서", "담당", "책임", "권한", "의무", "정보", "자료", "문서", "기록", "통계", "지표",
    "수치", "비율", "증가", "감소", "변화", "추이", "전망", "목표", "성과", "활용", "도입", "확산",
    "정착",
];

/// Bureaucratic/translationese phrases paired with plain-Korean rewrite guidance.
const BUREAUCRATIC_PATTERNS: &[(&str, &str, &str)] = &[
    (
        "double_passive",
        "되어지",
        "이중 피동입니다. '~되다' 또는 능동형으로 고쳐 쓰세요.",
    ),
    (
        "double_passive",
        "여지",
        "이중 피동 가능성이 있습니다. 능동 표현을 검토하세요.",
    ),
    (
        "double_passive",
        "불려지",
        "이중 피동입니다. '불리다'로 고쳐 쓰세요.",
    ),
    (
        "double_passive",
        "보여지",
        "이중 피동입니다. '보이다'로 고쳐 쓰세요.",
    ),
    (
        "double_passive",
        "쓰여지",
        "이중 피동입니다. '쓰이다'로 고쳐 쓰세요.",
    ),
    (
        "double_passive",
        "만들어지",
        "불필요한 피동입니다. 주어를 밝혀 능동형('만들다')으로 쓰세요.",
    ),
    (
        "translationese",
        "에 있어서",
        "번역투 표현입니다. '~에서' 또는 '~할 때'로 간결하게 다듬으세요.",
    ),
    (
        "translationese",
        "에 관하여",
        "번역투/공문투입니다. '~에 대해' 또는 '~을/를'로 줄여 쓰세요.",
    ),
    (
        "translationese",
        "에 대하여",
        "잦은 사용을 줄이고 목적격 조사('~을/를')로 직접 연결하세요.",
    ),
    (
        "translationese",
        "에 의해",
        "번역투 피동 구문입니다. 행위자를 주어로 삼는 능동문을 권장합니다.",
    ),
    (
        "translationese",
        "에 의하여",
        "번역투 피동 구문입니다. '~(으)로' 또는 능동문으로 고쳐 쓰세요.",
    ),
    (
        "translationese",
        "하는 바",
        "고어/공문투입니다. '~하므로' 또는 간결한 종결어미로 바꾸세요.",
    ),
    (
        "bureaucratic",
        "사료됨",
        "과도한 공문투입니다. '판단됨' 또는 '생각합니다'로 쉽게 쓰세요.",
    ),
    (
        "bureaucratic",
        "적 측면에서",
        "불필요한 명사화 구문입니다. '~면에서'로 간결하게 줄이세요.",
    ),
    (
        "bureaucratic",
        "하는 것이 가능",
        "번역투입니다. '~할 수 있다'로 간결하게 고치세요.",
    ),
    (
        "bureaucratic",
        "할 필요가 있",
        "장황한 표현입니다. '~해야 한다'로 명확히 표현하세요.",
    ),
];

const PASSIVE_PATTERNS: &[&str] = &[
    "되다",
    "된다",
    "되고",
    "되어",
    "되는",
    "됐다",
    "되었다",
    "되었습니다",
    "됩니다",
    "됨",
    "받다",
    "받는다",
    "받고",
    "받아",
    "받는",
    "당하다",
    "당한다",
    "이루어지",
    "진행되",
    "수행되",
    "적용되",
    "검토되",
    "제출되",
    "작성되",
    "처리되",
    "요구되",
    "판단되",
];

fn compute_korean_stylometry(
    paragraphs: &[&LocatedParagraph],
    sentences: &[SentenceRecord],
    characters: &CharacterInventory,
    manuscript: &ManuscriptMetrics,
) -> KoreanStylometry {
    let mut styl = KoreanStylometry::default();
    let ko_hanja_total =
        characters.hangul_syllables + characters.hangul_jamo + characters.hanja_chars;
    if ko_hanja_total == 0 {
        return styl;
    }

    styl.hanja_density = round4(characters.hanja_chars as f64 / ko_hanja_total as f64);

    let mut korean_tokens = 0usize;
    let mut sino_tokens = 0usize;
    let mut loanword_tokens = 0usize;
    let mut nominalization_count = 0usize;
    let mut passive_count = 0usize;
    let mut double_passive_count = 0usize;
    let mut jargon_count = 0usize;
    let mut hits = Vec::new();

    for lp in paragraphs {
        let text = lp.text.as_str();

        // Phrase-level bureaucratic & double-passive scan
        for &(cat, pat, suggestion) in BUREAUCRATIC_PATTERNS {
            let mut search_from = 0usize;
            while let Some(rel) = text[search_from..].find(pat) {
                let abs_pos = search_from + rel;
                if cat == "double_passive" {
                    double_passive_count += 1;
                    passive_count += 1;
                } else {
                    jargon_count += 1;
                    if pat == "에 의해" || pat == "에 의하여" {
                        passive_count += 1;
                    }
                }
                if hits.len() < 40 {
                    hits.push(StylometryHit {
                        category: cat.to_string(),
                        matched_expression: pat.to_string(),
                        suggestion: suggestion.to_string(),
                        section_idx: lp.section_idx,
                        paragraph_idx: lp.paragraph_idx,
                        context_snippet: extract_context_window(text, abs_pos, 24),
                    });
                }
                search_from = abs_pos + pat.len();
            }
        }

        // Token-level Sino-Korean, loanword, passive, and nominalization analysis
        for raw_tok in text.split_whitespace() {
            let tok = raw_tok.trim_matches(|c: char| {
                c.is_ascii_punctuation()
                    || matches!(c, '“' | '”' | '‘' | '’' | '「' | '」' | '·' | '※')
            });
            if tok.is_empty() {
                continue;
            }
            let has_hangul = tok.chars().any(is_hangul_syllable);
            let has_hanja = tok.chars().any(is_hanja);
            let has_latin = tok.chars().any(|c| c.is_ascii_alphabetic());

            if has_hangul || has_hanja {
                korean_tokens += 1;

                // Sino-Korean detection: explicit Hanja or matching high-frequency Sino-Korean root
                if has_hanja || SINO_KOREAN_ROOTS.iter().any(|root| tok.contains(root)) {
                    sino_tokens += 1;
                }

                // Loanword detection: embedded Latin code-switching or known loanword stem
                if has_latin || KOREAN_LOANWORD_STEMS.iter().any(|stem| tok.contains(stem)) {
                    loanword_tokens += 1;
                }

                // Nominalization (`~적`, `~화`, `~성`) detection on multi-syllable Korean tokens
                if is_nominalization_token(tok) {
                    nominalization_count += 1;
                    if hits.len() < 40 {
                        hits.push(StylometryHit {
                            category: "nominalization".to_string(),
                            matched_expression: tok.to_string(),
                            suggestion: "명사화 표현(~적/~화/~성)을 동사나 쉬운 고유어로 풀어쓰면 명료해집니다."
                                .to_string(),
                            section_idx: lp.section_idx,
                            paragraph_idx: lp.paragraph_idx,
                            context_snippet: truncate_chars(text, 70),
                        });
                    }
                }

                // Passive predicate detection (avoid double-counting already counted double-passives)
                if !tok.contains("되어지")
                    && !tok.contains("만들어지")
                    && PASSIVE_PATTERNS.iter().any(|p| tok.contains(p))
                {
                    passive_count += 1;
                }
            } else if has_latin {
                // Standalone English technical word inside a Korean document counts toward loanword load
                loanword_tokens += 1;
            }
        }
    }

    // Honorific register analysis per sentence
    let mut reg_counts: BTreeMap<String, usize> = BTreeMap::new();
    for s in sentences {
        if !s.text.chars().any(is_hangul_syllable) {
            continue;
        }
        let reg = detect_sentence_register(&s.text);
        if reg != HonorificRegister::Unknown {
            *reg_counts.entry(format!("{reg:?}")).or_insert(0) += 1;
        }
    }

    let dominant_register = resolve_dominant_register(&reg_counts);

    let token_denom = korean_tokens.max(1) as f64;
    let total_content = (korean_tokens + manuscript.english_word_count).max(1) as f64;
    let sent_denom = sentences.len().max(1) as f64;

    styl.sino_korean_ratio = round4((sino_tokens as f64 / token_denom).min(1.0));
    styl.loanword_ratio = round4((loanword_tokens as f64 / total_content).min(1.0));
    styl.native_korean_ratio =
        round4((1.0 - styl.sino_korean_ratio - styl.loanword_ratio).clamp(0.0, 1.0));
    styl.passive_expression_count = passive_count;
    styl.double_passive_count = double_passive_count;
    styl.passive_per_sentence = round3(passive_count as f64 / sent_denom);
    styl.nominalization_count = nominalization_count;
    styl.nominalization_ratio = round4((nominalization_count as f64 / token_denom).min(1.0));
    styl.bureaucratic_jargon_count = jargon_count;
    styl.hits = hits;
    styl.honorific_register = dominant_register;
    styl.register_counts = reg_counts;

    // Clarity Score (`0..=100`):
    // Starts at 100 and deducts for passive rate, double-passives, nominalization density,
    // bureaucratic jargon, and overly long mean sentence length.
    let avg_sent_chars = if !sentences.is_empty() {
        sentences.iter().map(|s| s.char_len).sum::<usize>() as f64 / sent_denom
    } else {
        0.0
    };
    let mut clarity = 100.0;
    clarity -= (styl.passive_per_sentence * 14.0).min(28.0);
    clarity -= (double_passive_count as f64 * 6.0).min(18.0);
    clarity -= (styl.nominalization_ratio * 90.0).min(24.0);
    clarity -= ((jargon_count as f64 / sent_denom) * 18.0).min(20.0);
    if avg_sent_chars > 55.0 {
        clarity -= ((avg_sent_chars - 55.0) * 0.45).min(22.0);
    }
    styl.clarity_score = round2(clarity.clamp(0.0, 100.0));

    // Korean Readability Index (`0..=100`, higher = easier):
    // Models difficulty from average eojeol length, sentence eojeol length, Hanja/Sino-Korean load,
    // loanword load, and clarity score.
    let avg_eojeols_per_sent = manuscript.eojeol_count as f64 / sent_denom;
    let avg_chars_eojeol = manuscript.avg_chars_per_eojeol;
    let mut kri = 100.0;
    // Sentence eojeol length penalty (ideal Korean prose: 8..14 eojeols/sentence)
    if avg_eojeols_per_sent > 8.0 {
        kri -= ((avg_eojeols_per_sent - 8.0) * 1.9).min(36.0);
    }
    // Eojeol complexity penalty (ideal: ~2.8..3.3 chars/eojeol)
    if avg_chars_eojeol > 2.8 {
        kri -= ((avg_chars_eojeol - 2.8) * 10.0).min(22.0);
    }
    // Sino-Korean / Hanja / Loanword cognitive load
    kri -= (styl.hanja_density * 45.0).min(18.0);
    kri -= (styl.sino_korean_ratio * 22.0).min(16.0);
    kri -= (styl.loanword_ratio * 18.0).min(12.0);
    // Blend 25% of clarity score
    let blended_kri = (kri.clamp(0.0, 100.0) * 0.75) + (styl.clarity_score * 0.25);
    styl.korean_readability_index = round2(blended_kri.clamp(0.0, 100.0));

    styl.grade_level = match styl.korean_readability_index {
        x if x >= 82.0 => KoreanReadingLevel::Elementary,
        x if x >= 68.0 => KoreanReadingLevel::MiddleSchool,
        x if x >= 52.0 => KoreanReadingLevel::HighSchool,
        x if x >= 36.0 => KoreanReadingLevel::University,
        _ => KoreanReadingLevel::Specialist,
    };

    styl
}

fn is_nominalization_token(tok: &str) -> bool {
    let chars: Vec<char> = tok.chars().collect();
    if chars.len() < 3 {
        return false;
    }
    // Check `~적`, `~적인`, `~적으로`, `~적이다`, `~적이`
    if tok.ends_with("적")
        || tok.ends_with("적인")
        || tok.ends_with("적으로")
        || tok.ends_with("적이다")
        || tok.ends_with("적이며")
        || tok.ends_with("적이")
    {
        // Exclude common short non-nominalization words like `목적`, `성적`, `실적`, `기적`, `흔적`
        let base = tok
            .trim_end_matches("적으로")
            .trim_end_matches("적이다")
            .trim_end_matches("적이며")
            .trim_end_matches("적인")
            .trim_end_matches("적이")
            .trim_end_matches("적");
        if base.chars().count() >= 2
            && !matches!(
                base,
                "목" | "성" | "실" | "기" | "흔" | "유" | "면" | "체" | "적"
            )
        {
            return true;
        }
    }
    // Check `~화`, `~화하다`, `~화되다`, `~화한`, `~화할`, `~화를`, `~화가`, `~화에`
    for suffix in [
        "화하다",
        "화되다",
        "화된다",
        "화되어",
        "화하는",
        "화를",
        "화가",
        "화에",
        "화한",
        "화",
    ] {
        if let Some(stem) = tok.strip_suffix(suffix)
            && stem.chars().count() >= 2
            && !matches!(
                stem,
                "문" | "전" | "영" | "변" | "평" | "강" | "조" | "대" | "신"
            )
        {
            return true;
        }
    }
    // Check `~성` nominalizations (`효율성`, `안정성`, `가능성`, `필요성`, `적합성`, etc.)
    for suffix in ["성을", "성이", "성에", "성은", "성도", "성"] {
        if let Some(stem) = tok.strip_suffix(suffix)
            && stem.chars().count() >= 2
            && !matches!(
                stem,
                "작" | "구" | "완" | "달" | "생" | "형" | "개" | "육" | "여" | "남"
            )
        {
            return true;
        }
    }
    false
}

fn detect_sentence_register(sentence: &str) -> HonorificRegister {
    let clean = sentence
        .trim()
        .trim_end_matches(|c: char| {
            matches!(
                c,
                '.' | '!' | '?' | '。' | '！' | '？' | '"' | '\'' | '”' | '’' | ')' | ']'
            )
        })
        .trim();
    if clean.is_empty() {
        return HonorificRegister::Unknown;
    }

    if clean.ends_with("습니다")
        || clean.ends_with("합니다")
        || clean.ends_with("됩니다")
        || clean.ends_with("입니다")
        || clean.ends_with("습니까")
        || clean.ends_with("합니까")
        || clean.ends_with("바랍니다")
        || clean.ends_with("드립니다")
    {
        return HonorificRegister::FormalHapsyo;
    }
    if let Some(stem) = clean
        .strip_suffix("니다")
        .or_else(|| clean.strip_suffix("니까"))
        && let Some(prev_ch) = stem.chars().last()
        && let Some((_, _, jong)) = decompose_hangul_syllable(prev_ch)
        && jong == 17
    {
        // Jongseong 17 == 'ㅂ' (`바꿉니다`, `갑니다`, `만듭니다`, `봅니다`, etc.)
        return HonorificRegister::FormalHapsyo;
    }
    if clean.ends_with("해요")
        || clean.ends_with("예요")
        || clean.ends_with("이에요")
        || clean.ends_with("어요")
        || clean.ends_with("아요")
        || clean.ends_with("세요")
        || clean.ends_with("네요")
        || clean.ends_with("군요")
    {
        return HonorificRegister::PoliteHaeyo;
    }
    if clean.ends_with("다") || clean.ends_with("까") || clean.ends_with("라") {
        return HonorificRegister::PlainHaera;
    }
    // Impersonal Korean administrative/bullet endings: `~함`, `~임`, `~됨`, `~음`, `~요망`, `~예정`, `~완료`
    if let Some(last_ch) = clean.chars().last()
        && let Some((_, _, jong)) = decompose_hangul_syllable(last_ch)
        && jong == 16
    {
        // Jongseong 16 == 'ㅁ' (`함`, `임`, `됨`, `음`, `봄`, `있음`, `없음`)
        return HonorificRegister::ImpersonalNominal;
    }
    if clean.ends_with("요망")
        || clean.ends_with("예정")
        || clean.ends_with("완료")
        || clean.ends_with("필요")
        || clean.ends_with("불가")
        || clean.ends_with("가능")
    {
        return HonorificRegister::ImpersonalNominal;
    }
    HonorificRegister::Unknown
}

fn resolve_dominant_register(counts: &BTreeMap<String, usize>) -> HonorificRegister {
    let total: usize = counts.values().sum();
    if total == 0 {
        return HonorificRegister::Unknown;
    }
    let mut ranked: Vec<(&String, usize)> = counts.iter().map(|(k, &v)| (k, v)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    let (top_key, top_count) = ranked[0];
    if (top_count as f64 / total as f64) < 0.60 && ranked.len() > 1 {
        return HonorificRegister::Mixed;
    }
    match top_key.as_str() {
        "FormalHapsyo" => HonorificRegister::FormalHapsyo,
        "PoliteHaeyo" => HonorificRegister::PoliteHaeyo,
        "PlainHaera" => HonorificRegister::PlainHaera,
        "ImpersonalNominal" => HonorificRegister::ImpersonalNominal,
        _ => HonorificRegister::Unknown,
    }
}

// ============================================================================
// English Readability Engine (Flesch-Kincaid, Coleman-Liau, ARI, Fog, SMOG)
// ============================================================================

/// Estimates English syllable count for a single alphabetic word using standard English
/// vowel-cluster, silent-`e`, `-le`, `-ed`, and `-es` rules.
pub fn count_english_syllables(word: &str) -> usize {
    let lower: String = word
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let bytes = lower.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return 0;
    }
    if len <= 3 {
        return 1;
    }

    let is_vowel = |b: u8| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y');

    let mut count = 0usize;
    let mut prev_vowel = false;
    for &b in bytes {
        let v = is_vowel(b);
        if v && !prev_vowel {
            count += 1;
        }
        prev_vowel = v;
    }

    // Silent trailing 'e' (except consonant + "le" like "table", "simple")
    if lower.ends_with('e') {
        let ends_consonant_le = len >= 3 && bytes[len - 2] == b'l' && !is_vowel(bytes[len - 3]);
        if !ends_consonant_le && !lower.ends_with("ee") && !lower.ends_with("ye") && count > 1 {
            count -= 1;
        }
    }

    // Silent "-ed" unless preceded by 't' or 'd'
    if lower.ends_with("ed") && len >= 4 {
        let prev = bytes[len - 3];
        if prev != b't' && prev != b'd' && count > 1 {
            count -= 1;
        }
    }

    // Silent "-es" unless preceded by sibilant (s, x, z, ch, sh, c, g)
    if lower.ends_with("es") && len >= 4 {
        let prev = bytes[len - 3];
        let sibilant = matches!(prev, b's' | b'x' | b'z' | b'c' | b'g' | b'h');
        if !sibilant && count > 1 {
            count -= 1;
        }
    }

    // Hiatus patterns like "ia", "io", "ua", "eo" that frequently form 2 syllables
    for pair in ["ia", "io", "ua", "eo", "iu"] {
        if lower.contains(pair) && !lower.ends_with("tion") && !lower.ends_with("sion") {
            count += 1;
            break;
        }
    }

    count.max(1)
}

fn compute_english_readability(sentences: &[SentenceRecord]) -> EnglishReadability {
    let mut en = EnglishReadability::default();
    let mut en_sentences = 0usize;

    for s in sentences {
        let mut words_in_sent = 0usize;
        for raw in s.text.split_whitespace() {
            let cleaned: String = raw
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '\'')
                .collect();
            let alpha_only: String = cleaned
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .collect();
            if alpha_only.is_empty() {
                continue;
            }
            words_in_sent += 1;
            en.word_count += 1;
            en.letter_digit_count += cleaned
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .count();
            let syl = count_english_syllables(&alpha_only);
            en.syllable_count += syl;
            if syl >= 3 && !is_simple_inflected_trisyllable(&alpha_only) {
                en.complex_word_count += 1;
            }
        }
        if words_in_sent > 0 {
            en_sentences += 1;
        }
    }

    en.sentence_count = en_sentences;
    if en.word_count == 0 || en.sentence_count == 0 {
        return en;
    }

    let w = en.word_count as f64;
    let s = en.sentence_count as f64;
    let syl = en.syllable_count as f64;
    let c = en.letter_digit_count as f64;
    let complex = en.complex_word_count as f64;

    let w_per_s = w / s;
    let syl_per_w = syl / w;
    let c_per_w = c / w;

    en.avg_words_per_sentence = round2(w_per_s);
    en.avg_syllables_per_word = round3(syl_per_w);

    // Flesch Reading Ease
    let fre = 206.835 - 1.015 * w_per_s - 84.6 * syl_per_w;
    en.flesch_reading_ease = round2(fre.clamp(-20.0, 120.0));

    // Flesch-Kincaid Grade Level
    let fkg = 0.39 * w_per_s + 11.8 * syl_per_w - 15.59;
    en.flesch_kincaid_grade = round2(fkg.max(0.0));

    // Coleman-Liau Index: L = letters per 100 words, S = sentences per 100 words
    let l100 = (c / w) * 100.0;
    let s100 = (s / w) * 100.0;
    let cli = 0.0588 * l100 - 0.296 * s100 - 15.8;
    en.coleman_liau_index = round2(cli.max(0.0));

    // Automated Readability Index (ARI)
    let ari = 4.71 * c_per_w + 0.5 * w_per_s - 21.43;
    en.automated_readability_index = round2(ari.max(0.0));

    // Gunning Fog Index
    let fog = 0.4 * (w_per_s + 100.0 * (complex / w));
    en.gunning_fog_index = round2(fog.max(0.0));

    // SMOG Grade
    let smog = 1.0430 * (complex * (30.0 / s)).sqrt() + 3.1291;
    en.smog_grade = round2(smog.max(0.0));

    en.consensus_grade = round2(
        (en.flesch_kincaid_grade + en.coleman_liau_index + en.automated_readability_index) / 3.0,
    );

    en
}

fn is_simple_inflected_trisyllable(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    for suffix in ["ed", "es", "ing"] {
        if let Some(stem) = lower.strip_suffix(suffix)
            && stem.len() >= 3
            && count_english_syllables(stem) <= 2
        {
            return true;
        }
    }
    false
}

// ============================================================================
// Reading & Speaking Time Estimation
// ============================================================================

fn compute_reading_time(
    characters: &CharacterInventory,
    manuscript: &ManuscriptMetrics,
    config: &ReadabilityConfig,
) -> ReadingTimeEstimate {
    let ko_chars =
        (characters.hangul_syllables + characters.hangul_jamo + characters.hanja_chars) as f64;
    let en_words = manuscript.english_word_count as f64;
    let ko_cpm = config.korean_reading_cpm.max(50.0);
    let ko_speak_cpm = config.korean_speaking_cpm.max(50.0);
    let en_wpm = config.english_reading_wpm.max(40.0);
    let en_speak_wpm = config.english_speaking_wpm.max(40.0);

    // Digits and symbols add a minor reading overhead (~600 cpm)
    let digit_minutes = characters.digits as f64 / 600.0;

    let read_min = (ko_chars / ko_cpm) + (en_words / en_wpm) + digit_minutes;
    let speak_min = (ko_chars / ko_speak_cpm) + (en_words / en_speak_wpm) + digit_minutes * 1.3;
    let skim_min = read_min * 0.45;

    let read_sec = read_min * 60.0;
    let speak_sec = speak_min * 60.0;
    let skim_sec = skim_min * 60.0;

    ReadingTimeEstimate {
        reading_seconds_silent: round1(read_sec),
        reading_minutes_silent: round2(read_min),
        speaking_seconds: round1(speak_sec),
        speaking_minutes: round2(speak_min),
        skimming_seconds: round1(skim_sec),
        skimming_minutes: round2(skim_min),
        korean_cpm_used: ko_cpm,
        english_wpm_used: en_wpm,
        formatted_reading_time: format_duration(read_sec),
        formatted_speaking_time: format_duration(speak_sec),
    }
}

fn format_duration(seconds: f64) -> String {
    let total = seconds.round().max(0.0) as u64;
    if total == 0 {
        return "0s".to_string();
    }
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}h {mins}m {secs}s")
    } else if mins > 0 {
        format!("{mins}m {secs}s")
    } else {
        format!("{secs}s")
    }
}

// ============================================================================
// Vocabulary Richness (TTR, Root-TTR, Herdan's C, MATTR, Bidirectional MTLD)
// ============================================================================

/// Computes bidirectional MTLD (Measure of Textual Lexical Diversity) per McCarthy & Jarvis (2010).
///
/// Returns `(mtld_forward, mtld_backward, mtld_average)`.
pub fn compute_mtld(tokens: &[String], threshold: f64) -> (f64, f64, f64) {
    if tokens.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let thresh = threshold.clamp(0.40, 0.95);
    let fwd = mtld_one_direction(tokens.iter().map(String::as_str), thresh);
    let bwd = mtld_one_direction(tokens.iter().rev().map(String::as_str), thresh);
    let avg = 0.5 * (fwd + bwd);
    (round2(fwd), round2(bwd), round2(avg))
}

fn mtld_one_direction<'a>(iter: impl Iterator<Item = &'a str>, threshold: f64) -> f64 {
    let mut factors = 0.0f64;
    let mut token_count = 0usize;
    let mut seg_len = 0usize;
    let mut seen: BTreeSet<&'a str> = BTreeSet::new();

    for tok in iter {
        token_count += 1;
        seg_len += 1;
        seen.insert(tok);
        let ttr = seen.len() as f64 / seg_len as f64;
        if ttr <= threshold {
            factors += 1.0;
            seg_len = 0;
            seen.clear();
        }
    }

    if seg_len > 0 {
        let partial_ttr = seen.len() as f64 / seg_len as f64;
        if (1.0 - threshold).abs() > f64::EPSILON {
            let partial = (1.0 - partial_ttr) / (1.0 - threshold);
            factors += partial.clamp(0.0, 1.0);
        }
    }

    if factors <= f64::EPSILON {
        token_count as f64
    } else {
        token_count as f64 / factors
    }
}

fn compute_vocabulary_richness(
    text: &str,
    mtld_threshold: f64,
    mattr_window: usize,
    top_terms_limit: usize,
) -> VocabularyRichness {
    let tokens = tokenize_for_vocab(text);
    let total = tokens.len();
    if total == 0 {
        return VocabularyRichness::default();
    }

    let mut freq: BTreeMap<String, usize> = BTreeMap::new();
    for tok in &tokens {
        *freq.entry(tok.clone()).or_insert(0) += 1;
    }

    let unique = freq.len();
    let hapax = freq.values().filter(|&&c| c == 1).count();
    let ttr = unique as f64 / total as f64;
    let root_ttr = unique as f64 / (total as f64).sqrt();
    let herdan_c = if total > 1 && unique > 1 {
        (unique as f64).ln() / (total as f64).ln()
    } else {
        0.0
    };

    // Moving-Average Type-Token Ratio (MATTR)
    let win = mattr_window.max(5);
    let mattr = if total <= win {
        ttr
    } else {
        let mut window_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for tok in tokens.iter().take(win) {
            *window_counts.entry(tok.as_str()).or_insert(0) += 1;
        }
        let mut ttr_sum = window_counts.len() as f64 / win as f64;
        let steps = total - win;
        for i in 0..steps {
            let out_tok = tokens[i].as_str();
            if let Some(c) = window_counts.get_mut(out_tok) {
                if *c <= 1 {
                    window_counts.remove(out_tok);
                } else {
                    *c -= 1;
                }
            }
            let in_tok = tokens[i + win].as_str();
            *window_counts.entry(in_tok).or_insert(0) += 1;
            ttr_sum += window_counts.len() as f64 / win as f64;
        }
        ttr_sum / (steps + 1) as f64
    };

    let (mtld_forward, mtld_backward, mtld) = compute_mtld(&tokens, mtld_threshold);

    let mut top_terms: Vec<(String, usize)> = freq
        .into_iter()
        .filter(|(t, _)| t.chars().count() >= 2)
        .collect();
    top_terms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_terms.truncate(top_terms_limit);

    VocabularyRichness {
        total_tokens: total,
        unique_types: unique,
        hapax_legomena: hapax,
        hapax_ratio: round4(hapax as f64 / unique.max(1) as f64),
        type_token_ratio: round4(ttr),
        root_ttr: round3(root_ttr),
        herdan_c: round4(herdan_c),
        mattr: round4(mattr),
        mtld_forward,
        mtld_backward,
        mtld,
        top_terms,
    }
}

fn tokenize_for_vocab(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if is_hangul_syllable(ch) || is_hanja(ch) || ch.is_ascii_alphanumeric() {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            let normalized = strip_common_korean_josa(&cur);
            if !normalized.is_empty() && !normalized.chars().all(|c| c.is_ascii_digit()) {
                out.push(normalized);
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        let normalized = strip_common_korean_josa(&cur);
        if !normalized.is_empty() && !normalized.chars().all(|c| c.is_ascii_digit()) {
            out.push(normalized);
        }
    }
    out
}

/// Lightweight suffix stripper for Korean postpositions (`조사`) to improve vocabulary/TTR accuracy.
pub(crate) fn strip_common_korean_josa(tok: &str) -> String {
    if !tok.chars().any(is_hangul_syllable) {
        return tok.to_string();
    }
    // Order longest suffixes first
    const SUFFIXES: &[&str] = &[
        "에서는",
        "으로는",
        "에게는",
        "한테는",
        "까지는",
        "부터는",
        "에서의",
        "으로서",
        "으로써",
        "에서도",
        "으로도",
        "에게는",
        "에서",
        "으로",
        "에게",
        "한테",
        "까지",
        "부터",
        "보다",
        "처럼",
        "같이",
        "마다",
        "조차",
        "마저",
        "밖에",
        "이나",
        "이며",
        "이고",
        "이다",
        "은",
        "는",
        "이",
        "가",
        "을",
        "를",
        "에",
        "의",
        "도",
        "만",
        "로",
        "와",
        "과",
    ];
    for suf in SUFFIXES {
        if let Some(stem) = tok.strip_suffix(suf)
            && stem.chars().count() >= 2
        {
            return stem.to_string();
        }
    }
    tok.to_string()
}

// ============================================================================
// Overall Score & Editorial Recommendations
// ============================================================================

fn compute_overall_readability_score(
    profile: LanguageProfile,
    characters: &CharacterInventory,
    ko: &KoreanStylometry,
    en: &EnglishReadability,
) -> f64 {
    let en_norm = en.flesch_reading_ease.clamp(0.0, 100.0);
    match profile {
        LanguageProfile::Empty => 0.0,
        LanguageProfile::Korean => ko.korean_readability_index,
        LanguageProfile::English => round2(en_norm),
        LanguageProfile::Bilingual => {
            let ko_weight = (characters.hangul_ratio + characters.hanja_ratio).max(0.01);
            let en_weight = characters.latin_ratio.max(0.01);
            let sum = ko_weight + en_weight;
            round2((ko.korean_readability_index * ko_weight + en_norm * en_weight) / sum)
        }
    }
}

fn build_recommendations(
    profile: LanguageProfile,
    sentences: &SentenceLengthStats,
    ko: &KoreanStylometry,
    en: &EnglishReadability,
    vocab: &VocabularyRichness,
    config: &ReadabilityConfig,
) -> Vec<String> {
    let mut recs = Vec::new();
    if profile == LanguageProfile::Empty {
        return recs;
    }

    if !sentences.long_sentences.is_empty() {
        recs.push(format!(
            "권장 길이({}자 / {}어절)를 초과하는 장문이 {}개 발견되었습니다. 두 문장으로 나누어 가독성을 높이세요.",
            config.long_sentence_char_threshold,
            config.long_sentence_eojeol_threshold,
            sentences.long_sentences.len()
        ));
    }

    if matches!(
        profile,
        LanguageProfile::Korean | LanguageProfile::Bilingual
    ) {
        if ko.double_passive_count > 0 {
            recs.push(format!(
                "이중 피동 표현이 {}건 감지되었습니다(~되어지다, ~보여지다 등). 간결한 능동형으로 교정하세요.",
                ko.double_passive_count
            ));
        }
        if ko.passive_per_sentence > 0.65 {
            recs.push(format!(
                "피동 표현 빈도가 높습니다(문장당 {:.2}회). 행위자를 주어로 삼는 능동 문장을 늘리세요.",
                ko.passive_per_sentence
            ));
        }
        if ko.nominalization_ratio > 0.14 {
            recs.push(format!(
                "명사화(~적/~화/~성) 비율이 {:.1}%로 높습니다. 동사 중심 표현으로 풀어쓰기를 권장합니다.",
                ko.nominalization_ratio * 100.0
            ));
        }
        if ko.honorific_register == HonorificRegister::Mixed {
            recs.push(
                "문장 종결 어미(합쇼체/해요체/해라체/개조식)가 혼재되어 있습니다. 문서 전체 문체를 통일하세요."
                    .to_string(),
            );
        }
        if ko.hanja_density > 0.15 {
            recs.push(format!(
                "한자 비중이 {:.1}%로 높습니다. 일반 독자 대상 문서라면 한글 병기 또는 순화어 사용을 검토하세요.",
                ko.hanja_density * 100.0
            ));
        }
    }

    if matches!(
        profile,
        LanguageProfile::English | LanguageProfile::Bilingual
    ) && en.word_count >= 30
        && en.flesch_kincaid_grade > 14.0
    {
        recs.push(format!(
            "English prose reads at Flesch-Kincaid Grade {:.1}; simplify complex multisyllabic words and shorten clauses.",
            en.flesch_kincaid_grade
        ));
    }

    if vocab.total_tokens >= 60 && vocab.mtld < 35.0 {
        recs.push(format!(
            "어휘 다양성(MTLD {:.1})이 낮습니다. 반복 어휘를 유의어로 다변화하면 전달력이 향상됩니다.",
            vocab.mtld
        ));
    }

    recs
}

// ============================================================================
// Formatting & Math Helpers
// ============================================================================

fn extract_context_window(text: &str, byte_pos: usize, radius_chars: usize) -> String {
    let char_idx = text[..byte_pos.min(text.len())].chars().count();
    let chars: Vec<char> = text.chars().collect();
    let start = char_idx.saturating_sub(radius_chars);
    let end = (char_idx + radius_chars + 12).min(chars.len());
    let mut s = String::new();
    if start > 0 {
        s.push('…');
    }
    for &c in &chars[start..end] {
        s.push(c);
    }
    if end < chars.len() {
        s.push('…');
    }
    s
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[inline]
fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[inline]
fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}
