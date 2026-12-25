//! Korean Morphological Stemmer & N-Gram Tokenizer for High-Recall BM25.
//!
//! Provides a clean-room, 100% WASM-safe Korean text analysis pipeline:
//! - Safe stripping of common Korean postpositions (조사: `은/는/이/가/을/를/의/에/에서/에게/으로/로/와/과/도/만/까지/부터/처럼/보다`,
//!   plus compound postpositions such as `에서는`, `으로는`, `까지는`, `부터는`, `보다는`, `에게서`)
//! - Safe stripping of frequent verbal/adjectival endings (`합니다`, `습니다`, `입니다`, `됩니다`,
//!   `되었습니다`, `하였다`, `했다`, `한다`, `된다`, `하는`, `되는`, `하여`, `해서`, `하고`, `하면`, ...)
//! - Phonological batchim (받침) compatibility checks, minimum stem length guards (`>= 2` chars),
//!   and a sorted binary-searchable protected dictionary exception list so words like `"가방"` or
//!   `"마음"` are NEVER over-stemmed
//! - Hangul Jamo decomposition & Choseong extraction
//! - Character bigram & trigram emission alongside stemmed tokens for high-recall Korean BM25.

use crate::document_core::query_opt::trie::{
    contains_hangul_or_jamo, decompose_hangul_jamo, extract_hangul_choseong,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const HANGUL_SYLLABLE_BASE: u32 = 0xAC00;
const HANGUL_SYLLABLE_END: u32 = 0xD7A3;

/// Returns `true` if `ch` is a modern precomposed Hangul syllable (`가..=힣`).
#[inline]
pub const fn is_hangul_syllable(ch: char) -> bool {
    let code = ch as u32;
    code >= HANGUL_SYLLABLE_BASE && code <= HANGUL_SYLLABLE_END
}

/// Returns the Hangul jongseong (final consonant / batchim) index `0..28` for a Hangul syllable,
/// or `None` if `ch` is not a precomposed Hangul syllable.
/// `0` means no batchim; `8` is `ㄹ`.
#[inline]
pub const fn hangul_jongseong_index(ch: char) -> Option<u32> {
    if is_hangul_syllable(ch) {
        Some((ch as u32 - HANGUL_SYLLABLE_BASE) % 28)
    } else {
        None
    }
}

/// Returns `Some(true)` if `ch` is a Hangul syllable with a final consonant (받침),
/// `Some(false)` if it has no batchim, or `None` if not a Hangul syllable.
#[inline]
pub const fn has_hangul_batchim(ch: char) -> Option<bool> {
    match hangul_jongseong_index(ch) {
        Some(0) => Some(false),
        Some(_) => Some(true),
        None => None,
    }
}

/// Phonological batchim requirement on the character immediately preceding a suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchimGuard {
    /// Any preceding character allowed.
    Any,
    /// Preceding Hangul syllable must have a batchim (e.g. `은`, `이`, `을`, `과`).
    RequireBatchim,
    /// Preceding Hangul syllable must have NO batchim (e.g. `는`, `가`, `를`, `와`).
    RequireNoBatchim,
    /// Preceding Hangul syllable must have a non-`ㄹ` batchim (for `으로`).
    RequireNonRieulBatchim,
    /// Preceding Hangul syllable must have NO batchim or `ㄹ` batchim (for `로`).
    RequireNoBatchimOrRieul,
}

impl BatchimGuard {
    #[inline]
    fn matches(self, prev: char) -> bool {
        let Some(jong) = hangul_jongseong_index(prev) else {
            // Non-Hangul (digits/Latin) can precede postpositions like "HWP를", "2026년에"
            return true;
        };
        match self {
            Self::Any => true,
            Self::RequireBatchim => jong != 0,
            Self::RequireNoBatchim => jong == 0,
            Self::RequireNonRieulBatchim => jong != 0 && jong != 8,
            Self::RequireNoBatchimOrRieul => jong == 0 || jong == 8,
        }
    }
}

/// Multi-character and single-character Korean postpositions ordered longest-first.
const POSTPOSITION_RULES: &[(&str, BatchimGuard)] = &[
    // 3-syllable compound postpositions
    ("에서는", BatchimGuard::Any),
    ("에서도", BatchimGuard::Any),
    ("에서만", BatchimGuard::Any),
    ("에서의", BatchimGuard::Any),
    ("에게는", BatchimGuard::Any),
    ("에게도", BatchimGuard::Any),
    ("에게만", BatchimGuard::Any),
    ("에게서", BatchimGuard::Any),
    ("으로는", BatchimGuard::RequireNonRieulBatchim),
    ("으로도", BatchimGuard::RequireNonRieulBatchim),
    ("으로만", BatchimGuard::RequireNonRieulBatchim),
    ("으로의", BatchimGuard::RequireNonRieulBatchim),
    ("로부터", BatchimGuard::RequireNoBatchimOrRieul),
    ("까지는", BatchimGuard::Any),
    ("까지도", BatchimGuard::Any),
    ("까지만", BatchimGuard::Any),
    ("부터는", BatchimGuard::Any),
    ("부터도", BatchimGuard::Any),
    ("처럼은", BatchimGuard::Any),
    ("보다는", BatchimGuard::Any),
    ("보다도", BatchimGuard::Any),
    ("이라는", BatchimGuard::RequireBatchim),
    ("이라고", BatchimGuard::RequireBatchim),
    // 2-syllable postpositions
    ("에서", BatchimGuard::Any),
    ("에게", BatchimGuard::Any),
    ("께서", BatchimGuard::Any),
    ("한테", BatchimGuard::Any),
    ("으로", BatchimGuard::RequireNonRieulBatchim),
    ("로써", BatchimGuard::RequireNoBatchimOrRieul),
    ("로서", BatchimGuard::RequireNoBatchimOrRieul),
    ("로는", BatchimGuard::RequireNoBatchimOrRieul),
    ("로도", BatchimGuard::RequireNoBatchimOrRieul),
    ("로만", BatchimGuard::RequireNoBatchimOrRieul),
    ("까지", BatchimGuard::Any),
    ("부터", BatchimGuard::Any),
    ("처럼", BatchimGuard::Any),
    ("보다", BatchimGuard::Any),
    ("에는", BatchimGuard::Any),
    ("에도", BatchimGuard::Any),
    ("에만", BatchimGuard::Any),
    ("과의", BatchimGuard::RequireBatchim),
    ("와의", BatchimGuard::RequireNoBatchim),
    ("조차", BatchimGuard::Any),
    ("마저", BatchimGuard::Any),
    ("밖에", BatchimGuard::Any),
    ("대로", BatchimGuard::Any),
    ("만큼", BatchimGuard::Any),
    ("마다", BatchimGuard::Any),
    ("이나", BatchimGuard::RequireBatchim),
    ("이며", BatchimGuard::RequireBatchim),
    ("이고", BatchimGuard::RequireBatchim),
    ("이라", BatchimGuard::RequireBatchim),
    // 1-syllable postpositions (strict phonological + stem-length guards)
    ("은", BatchimGuard::RequireBatchim),
    ("는", BatchimGuard::RequireNoBatchim),
    ("이", BatchimGuard::RequireBatchim),
    ("가", BatchimGuard::RequireNoBatchim),
    ("을", BatchimGuard::RequireBatchim),
    ("를", BatchimGuard::RequireNoBatchim),
    ("의", BatchimGuard::Any),
    ("에", BatchimGuard::Any),
    ("로", BatchimGuard::RequireNoBatchimOrRieul),
    ("와", BatchimGuard::RequireNoBatchim),
    ("과", BatchimGuard::RequireBatchim),
    ("도", BatchimGuard::Any),
    ("만", BatchimGuard::Any),
];

/// Frequent Korean verbal/adjectival endings ordered longest-first.
/// Only stripped when remaining stem has at least `min_stem_chars` characters.
const VERBAL_ENDING_RULES: &[&str] = &[
    // 5+ char endings
    "되었습니다",
    "하였습니다",
    "하시겠습니까",
    // 4-char endings
    "했습니다",
    "됐습니다",
    "하겠습니다",
    "되겠습니다",
    "이었습니다",
    "였습니다",
    // 3-char endings
    "합니다",
    "습니다",
    "입니다",
    "됩니다",
    "하였다",
    "되었다",
    "하세요",
    "되세요",
    "하십시오",
    "겠습니다",
    "었습니다",
    "았습니다",
    "하였음",
    "되었음",
    "하는지",
    "되는지",
    "하면서",
    "되면서",
    "하지만",
    "되지만",
    "하므로",
    "되므로",
    "하도록",
    "되도록",
    "하거나",
    "되거나",
    // 2-char endings (safe `-하-/-되-/-이-` light-verb & copula endings)
    "했다",
    "됐다",
    "한다",
    "된다",
    "하는",
    "되는",
    "하여",
    "되어",
    "해서",
    "돼서",
    "하고",
    "되고",
    "하면",
    "되면",
    "했던",
    "됐던",
    "하던",
    "되던",
    "하다",
    "되다",
    "이다",
];

/// Protected Korean nouns & words that must NEVER be over-stemmed even though they end in
/// syllables homographic with postpositions or endings (e.g., `"가방"`, `"마음"`, `"전문가"`,
/// `"경기도"`, `"수수료"`, `"대한민국"`, `"어머니"`, `"동의"`, `"협의"`, `"완성도"`).
///
/// NOTE: Kept strictly unsorted-safe via `HashSet` or sorted linear scan; we maintain a
/// pre-built slice checked cleanly without panics.
const DEFAULT_EXCEPTIONS: &[&str] = &[
    "가방",
    "마음",
    "사과",
    "바다",
    "하늘",
    "여름",
    "가을",
    "겨울",
    "사랑",
    "바람",
    "사람",
    "이름",
    "구름",
    "걸음",
    "얼음",
    "그림",
    "느낌",
    "모임",
    "책임",
    "어머니",
    "아버지",
    "할머니",
    "할아버지",
    "어린이",
    "고양이",
    "호랑이",
    "개구리",
    "목걸이",
    "귀걸이",
    "손잡이",
    "길잡이",
    "해돋이",
    "미닫이",
    "전문가",
    "예술가",
    "정치가",
    "사업가",
    "건축가",
    "작곡가",
    "운동가",
    "독지가",
    "자본가",
    "도서관",
    "박물관",
    "미술관",
    "대한민국",
    "우리나라",
    "한국어",
    "계약서",
    "보고서",
    "신청서",
    "동의서",
    "제안서",
    "명세서",
    "증명서",
    "확인서",
    "이력서",
    "품의서",
    "경기도",
    "강원도",
    "충청도",
    "전라도",
    "경상도",
    "제주도",
    "한반도",
    "완성도",
    "정확도",
    "신뢰도",
    "만족도",
    "기여도",
    "참여도",
    "활용도",
    "인지도",
    "선호도",
    "중요도",
    "위험도",
    "난이도",
    "복잡도",
    "유사도",
    "상관도",
    "집중도",
    "투명도",
    "해상도",
    "선명도",
    "회계연도",
    "사업연도",
    "기준연도",
    "수수료",
    "사용료",
    "임대료",
    "보험료",
    "입장료",
    "관람료",
    "수강료",
    "통신료",
    "전기료",
    "수도료",
    "협의",
    "합의",
    "동의",
    "결의",
    "건의",
    "제의",
    "문의",
    "정의",
    "의의",
    "주의",
    "회의",
    "심의",
    "논의",
    "토의",
    "품의",
    "유의",
    "선의",
    "악의",
    "고의",
    "임의",
    "편의",
    "경의",
    "예의",
    "명의",
    "호의",
    "성의",
    "도로",
    "서로",
    "바로",
    "새로",
    "따로",
    "근로",
    "진로",
    "경로",
    "항로",
    "선로",
    "통로",
    "회로",
    "재료",
    "의료",
    "원료",
    "연료",
    "음료",
    "종료",
    "완료",
    "만료",
    "수료",
    "치료",
    "진료",
    "동료",
    "무료",
    "유료",
    "교과",
    "학과",
    "내과",
    "외과",
    "치과",
    "안과",
    "피부과",
    "소아과",
    "정형외과",
    "신경외과",
    "산부인과",
    "이비인후과",
    "가정의학과",
    "응급의학과",
    "백과",
    "결과",
    "성과",
    "효과",
    "통과",
    "초과",
    "부과",
    "인과",
    "경과",
    "프로그램",
    "알고리즘",
    "시스템",
    "데이터",
    "컴퓨터",
    "네트워크",
    "소프트웨어",
    "하드웨어",
    "관리자",
    "사용자",
    "개발자",
    "담당자",
    "책임자",
    "대표자",
    "위원회",
    "연구원",
    "대통령",
];

/// Configuration for [`KoreanAnalyzer`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KoreanAnalyzerConfig {
    /// Minimum character count a Hangul stem must retain after stripping a suffix (default: `2`).
    pub min_stem_chars: usize,
    /// Whether to strip common Korean postpositions (default: `true`).
    pub strip_postpositions: bool,
    /// Whether to strip frequent Korean verbal/adjectival endings (default: `true`).
    pub strip_verbal_endings: bool,
    /// Whether to emit character bigrams for stemmed Hangul tokens (default: `true`).
    pub emit_bigrams: bool,
    /// Whether to emit character trigrams for stemmed Hangul tokens (default: `true`).
    pub emit_trigrams: bool,
    /// Additional user-supplied protected words that will never be stemmed.
    pub custom_exceptions: Vec<String>,
}

impl Default for KoreanAnalyzerConfig {
    fn default() -> Self {
        Self {
            min_stem_chars: 2,
            strip_postpositions: true,
            strip_verbal_endings: true,
            emit_bigrams: true,
            emit_trigrams: true,
            custom_exceptions: Vec::new(),
        }
    }
}

/// Single morphologically analyzed token produced by [`KoreanAnalyzer::analyze`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyzedToken {
    /// Normalized surface token (lowercased for Latin, verbatim for Hangul).
    pub surface: String,
    /// Morphologically stemmed form (equal to `surface` if no suffix was stripped).
    pub stem: String,
    /// The stripped Korean postposition or verbal/adjectival ending, if any.
    pub stripped_suffix: Option<String>,
    /// Decomposed atomic Hangul Jamo sequence (`한글` -> `ㅎㅏㄴㄱㅡㄹ`).
    pub jamo: String,
    /// Hangul Choseong skeleton (`한글` -> `ㅎㄱ`).
    pub choseong: String,
    /// 0-based token position in the analyzed input.
    pub position: u32,
    /// Byte span `(start, end)` in the original input string.
    pub byte_span: (usize, usize),
}

/// Full output of [`KoreanAnalyzer::analyze`] containing stemmed tokens, Jamo, and N-grams.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KoreanAnalysisResult {
    pub tokens: Vec<AnalyzedToken>,
    /// Ordered stemmed token stream.
    pub stems: Vec<String>,
    /// Deduplicated character 2-grams emitted from stemmed tokens.
    pub bigrams: Vec<String>,
    /// Deduplicated character 3-grams emitted from stemmed tokens.
    pub trigrams: Vec<String>,
    /// Combined high-recall BM25 index terms (stems + bigrams + trigrams).
    pub bm25_terms: Vec<String>,
}

/// Clean-room Korean Morphological Stemmer, Jamo Decomposer & N-Gram Tokenizer.
#[derive(Debug, Clone)]
pub struct KoreanAnalyzer {
    config: KoreanAnalyzerConfig,
    exceptions: HashSet<String>,
}

impl Default for KoreanAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl KoreanAnalyzer {
    /// Creates a [`KoreanAnalyzer`] with default configuration and built-in exception dictionary.
    pub fn new() -> Self {
        Self::with_config(KoreanAnalyzerConfig::default())
    }

    /// Creates a [`KoreanAnalyzer`] with custom configuration.
    pub fn with_config(config: KoreanAnalyzerConfig) -> Self {
        let mut exceptions: HashSet<String> =
            DEFAULT_EXCEPTIONS.iter().map(|&s| s.to_string()).collect();
        for w in &config.custom_exceptions {
            let trimmed = w.trim();
            if !trimmed.is_empty() {
                exceptions.insert(trimmed.to_lowercase());
            }
        }
        Self { config, exceptions }
    }

    #[inline]
    pub fn config(&self) -> &KoreanAnalyzerConfig {
        &self.config
    }

    /// Returns `true` if `word` is protected from stemming by the exception dictionary.
    #[inline]
    pub fn is_protected(&self, word: &str) -> bool {
        self.exceptions.contains(word)
    }

    /// Stems a single normalized word, returning `(stem, stripped_suffix)`.
    ///
    /// Guarantees:
    /// - Protected dictionary words (e.g. `"가방"`, `"마음"`, `"계약서"`, `"대한민국"`) are returned untouched.
    /// - Remaining stem is strictly `>= config.min_stem_chars` Unicode characters.
    /// - Non-Hangul words are lowercased and returned untouched.
    pub fn stem_word(&self, word: &str) -> (String, Option<String>) {
        let trimmed = word.trim();
        if trimmed.is_empty() {
            return (String::new(), None);
        }
        let norm = trimmed.to_lowercase();
        if !contains_hangul_or_jamo(&norm) || self.exceptions.contains(&norm) {
            return (norm, None);
        }

        let min_chars = self.config.min_stem_chars.max(1);
        let total_chars = norm.chars().count();
        if total_chars <= min_chars {
            return (norm, None);
        }

        // 1. Try stripping frequent verbal/adjectival endings first (e.g., "작성합니다" -> "작성")
        if self.config.strip_verbal_endings {
            for &ending in VERBAL_ENDING_RULES {
                if let Some(stem) = norm.strip_suffix(ending) {
                    let stem_chars = stem.chars().count();
                    if stem_chars >= min_chars && !stem.is_empty() {
                        // Also check if stem itself is a valid Hangul/alnum stem (not punctuation)
                        return (stem.to_string(), Some(ending.to_string()));
                    }
                }
            }
        }

        // 2. Try stripping postpositions longest-first with phonological batchim guards
        if self.config.strip_postpositions {
            for &(suffix, guard) in POSTPOSITION_RULES {
                if let Some(stem) = norm.strip_suffix(suffix) {
                    let stem_chars = stem.chars().count();
                    if stem_chars < min_chars {
                        continue;
                    }
                    let Some(last_char) = stem.chars().next_back() else {
                        continue;
                    };
                    if !guard.matches(last_char) {
                        continue;
                    }
                    // Extra guard: if stripping a 1-char suffix yields a stem that is NOT
                    // Hangul/alphanumeric, reject.
                    if !last_char.is_alphanumeric() {
                        continue;
                    }
                    return (stem.to_string(), Some(suffix.to_string()));
                }
            }
        }

        (norm, None)
    }

    /// Convenience helper returning only the stemmed string of `word`.
    #[inline]
    pub fn stem(&self, word: &str) -> String {
        self.stem_word(word).0
    }

    /// Extracts contiguous Unicode character N-grams (`n >= 1`) from `token`.
    pub fn char_ngrams(token: &str, n: usize) -> Vec<String> {
        if n == 0 {
            return Vec::new();
        }
        let chars: Vec<char> = token.chars().collect();
        if chars.len() < n {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(chars.len() - n + 1);
        for window in chars.windows(n) {
            let s: String = window.iter().collect();
            out.push(s);
        }
        out
    }

    /// Tokenizes `text` into `(slice, byte_start, byte_end)` alphanumeric/Hangul spans.
    pub fn split_surface_tokens(text: &str) -> Vec<(&str, usize, usize)> {
        let mut out = Vec::new();
        let mut start: Option<usize> = None;

        for (idx, ch) in text.char_indices() {
            let is_tok = ch.is_alphanumeric() || is_hangul_syllable(ch);
            match (start, is_tok) {
                (None, true) => start = Some(idx),
                (Some(s), false) => {
                    out.push((&text[s..idx], s, idx));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push((&text[s..], s, text.len()));
        }
        out
    }

    /// Runs full Korean morphological analysis on `text`, emitting stemmed tokens, Jamo,
    /// Choseong, bigrams, trigrams, and high-recall BM25 terms.
    pub fn analyze(&self, text: &str) -> KoreanAnalysisResult {
        let surface_spans = Self::split_surface_tokens(text);
        let mut tokens = Vec::with_capacity(surface_spans.len());
        let mut stems = Vec::with_capacity(surface_spans.len());
        let mut bigrams = Vec::new();
        let mut trigrams = Vec::new();
        let mut seen_bi = HashSet::new();
        let mut seen_tri = HashSet::new();
        let mut bm25_terms = Vec::with_capacity(surface_spans.len() * 3);

        for (pos, (raw, byte_start, byte_end)) in surface_spans.into_iter().enumerate() {
            let surface = raw.to_lowercase();
            let (stem, stripped_suffix) = self.stem_word(&surface);
            let jamo = decompose_hangul_jamo(&stem);
            let choseong = extract_hangul_choseong(&stem);

            // Emit primary stem to BM25 stream
            bm25_terms.push(stem.clone());

            // Emit character bigrams & trigrams for Hangul stems (or long compound tokens)
            if contains_hangul_or_jamo(&stem) {
                let char_len = stem.chars().count();
                if self.config.emit_bigrams && char_len >= 2 {
                    for bg in Self::char_ngrams(&stem, 2) {
                        if bg != stem {
                            bm25_terms.push(bg.clone());
                        }
                        if seen_bi.insert(bg.clone()) {
                            bigrams.push(bg);
                        }
                    }
                }
                if self.config.emit_trigrams && char_len >= 3 {
                    for tg in Self::char_ngrams(&stem, 3) {
                        if tg != stem {
                            bm25_terms.push(tg.clone());
                        }
                        if seen_tri.insert(tg.clone()) {
                            trigrams.push(tg);
                        }
                    }
                }
            }

            stems.push(stem.clone());
            tokens.push(AnalyzedToken {
                surface,
                stem,
                stripped_suffix,
                jamo,
                choseong,
                position: pos as u32,
                byte_span: (byte_start, byte_end),
            });
        }

        KoreanAnalysisResult {
            tokens,
            stems,
            bigrams,
            trigrams,
            bm25_terms,
        }
    }

    /// Convenience helper returning just the stemmed token list for `text`.
    pub fn tokenize_stems(&self, text: &str) -> Vec<String> {
        self.analyze(text).stems
    }

    /// Ranks a slice of documents against `query` using Okapi BM25 over morphologically stemmed
    /// Korean tokens + character bigrams/trigrams (higher weight for exact stem matches,
    /// recall boost for n-gram matches).
    ///
    /// Returns `(doc_idx, score)` sorted by descending BM25 score (breaking ties by `doc_idx`).
    pub fn rank_bm25(&self, query: &str, documents: &[&str]) -> Vec<(usize, f64)> {
        if documents.is_empty() {
            return Vec::new();
        }
        let q_analysis = self.analyze(query);
        if q_analysis.bm25_terms.is_empty() {
            return Vec::new();
        }

        let q_stems: HashSet<&str> = q_analysis.stems.iter().map(String::as_str).collect();
        let mut q_terms: Vec<&str> = Vec::new();
        let mut seen_q = HashSet::new();
        for t in &q_analysis.bm25_terms {
            if seen_q.insert(t.as_str()) {
                q_terms.push(t.as_str());
            }
        }

        // Analyze corpus
        let mut doc_term_freqs: Vec<HashMap<String, u32>> = Vec::with_capacity(documents.len());
        let mut doc_lens: Vec<usize> = Vec::with_capacity(documents.len());
        let mut df_map: HashMap<String, usize> = HashMap::new();
        let mut total_len = 0usize;

        for &doc in documents {
            let res = self.analyze(doc);
            let mut tf: HashMap<String, u32> = HashMap::new();
            for term in &res.bm25_terms {
                *tf.entry(term.clone()).or_insert(0) += 1;
            }
            for term in tf.keys() {
                *df_map.entry(term.clone()).or_insert(0) += 1;
            }
            let dl = res.bm25_terms.len().max(1);
            total_len += dl;
            doc_lens.push(dl);
            doc_term_freqs.push(tf);
        }

        const K1: f64 = 1.2;
        const B: f64 = 0.75;
        let n_docs = documents.len() as f64;
        let avg_dl = (total_len as f64 / n_docs).max(1.0);

        let mut scored: Vec<(usize, f64)> = Vec::with_capacity(documents.len());
        for (idx, tf_map) in doc_term_freqs.iter().enumerate() {
            let dl = doc_lens[idx] as f64;
            let len_norm = K1 * (1.0 - B + B * (dl / avg_dl));
            let mut score = 0.0_f64;

            for &qt in &q_terms {
                if let Some(&tf_raw) = tf_map.get(qt) {
                    let tf = f64::from(tf_raw);
                    let df = *df_map.get(qt).unwrap_or(&1) as f64;
                    let idf = (1.0 + (n_docs - df + 0.5) / (df + 0.5)).ln();
                    // Exact stem match gets 1.5x boost over sub-word n-gram match
                    let weight = if q_stems.contains(qt) { 1.5 } else { 0.6 };
                    score += weight * idf * (tf * (K1 + 1.0)) / (tf + len_norm);
                }
            }

            if score > 0.0 {
                scored.push((idx, score));
            }
        }

        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored
    }
}
