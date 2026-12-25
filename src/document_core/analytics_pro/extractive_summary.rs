//! Pure-Rust TextRank / LexRank Extractive Summarizer & Keyword/Keyphrase Extractor.
//!
//! Features:
//! - Bilingual Korean & English tokenization with Korean postposition (`조사`) & predicate-ending
//!   stripping, lightweight English suffix normalization, and curated stopword filtering
//! - TF-IDF cosine similarity, symmetric BM25 sentence overlap similarity, and Hybrid TF-IDF + BM25
//!   sentence graph construction (with sparse LexRank edge thresholding)
//! - Deterministic power-iteration PageRank / TextRank with dangling-node mass redistribution and
//!   strict epsilon convergence tracking
//! - Structural lead-position bias (exponential document lead + section lead bonus) and
//!   title/heading semantic overlap boost
//! - Maximal Marginal Relevance (MMR) greedy reranking with redundancy penalty and strict
//!   deterministic tie-breaking
//! - Unigram keyword extraction (co-occurrence TextRank + TF-IDF + title/heading boost) and
//!   bilingual Korean/English noun-phrase keyphrase extraction with sub-phrase absorption.

use super::readability_ko::{
    is_hangul_syllable, is_hanja, split_sentences_bilingual, strip_common_korean_josa,
};
use crate::model::{Document, HeadingKind, InlineControl, Paragraph};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ============================================================================
// Configuration & Similarity Metrics
// ============================================================================

/// Pairwise sentence similarity kernel for the TextRank / LexRank graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SimilarityMetric {
    /// L2-normalized TF-IDF cosine similarity (`LexRank`).
    TfIdfCosine,
    /// Symmetrized Okapi BM25 overlap similarity normalized to `[0, 1]`.
    Bm25Overlap,
    /// Weighted blend (`0.55 * TfIdfCosine + 0.45 * Bm25Overlap`) for robust bilingual scoring.
    #[default]
    HybridTfIdfBm25,
}

/// Configuration for [`summarize_document`] and [`summarize_text`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryConfig {
    /// Maximum number of sentences to extract (overridden if `compression_ratio` yields fewer).
    pub max_sentences: usize,
    /// Optional target compression ratio (`0.05..=0.80`) relative to total candidate sentences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression_ratio: Option<f64>,
    /// Minimum non-whitespace character length for a sentence to enter the summary graph.
    pub min_sentence_chars: usize,
    /// Maximum character length before a sentence is penalized or truncated in snippets.
    pub max_sentence_chars: usize,
    /// PageRank damping factor `d` (classic TextRank = `0.85`).
    pub damping_factor: f64,
    /// Maximum power-iteration rounds.
    pub max_iterations: usize,
    /// L1 convergence epsilon (`sum_i |r_new[i] - r_old[i]| < epsilon`).
    pub convergence_epsilon: f64,
    /// Minimum edge weight to keep in the sentence similarity graph (LexRank sparsity threshold).
    pub similarity_threshold: f64,
    /// Pairwise sentence similarity kernel.
    pub similarity_metric: SimilarityMetric,
    /// BM25 term-saturation parameter `k1` (default `1.5`).
    pub bm25_k1: f64,
    /// BM25 length-normalization parameter `b` (default `0.75`).
    pub bm25_b: f64,
    /// Weight of document/section lead-position bias (`0.0..=1.0`).
    pub lead_bias_weight: f64,
    /// Weight of title & heading overlap boost (`0.0..=1.0`).
    pub heading_overlap_weight: f64,
    /// Maximal Marginal Relevance trade-off `lambda` (`1.0` = pure relevance, `0.0` = pure diversity).
    pub mmr_lambda: f64,
    /// Number of top unigram keywords to return.
    pub top_k_keywords: usize,
    /// Number of top multi-word keyphrases to return.
    pub top_k_keyphrases: usize,
    /// Whether to return selected sentences in original document order (`true`) or rank order (`false`).
    pub preserve_document_order: bool,
    /// Whether to include table cell text as candidate summary sentences.
    pub include_table_text: bool,
}

impl Default for SummaryConfig {
    fn default() -> Self {
        Self {
            max_sentences: 5,
            compression_ratio: None,
            min_sentence_chars: 14,
            max_sentence_chars: 600,
            damping_factor: 0.85,
            max_iterations: 100,
            convergence_epsilon: 1e-6,
            similarity_threshold: 0.04,
            similarity_metric: SimilarityMetric::HybridTfIdfBm25,
            bm25_k1: 1.5,
            bm25_b: 0.75,
            lead_bias_weight: 0.20,
            heading_overlap_weight: 0.25,
            mmr_lambda: 0.70,
            top_k_keywords: 12,
            top_k_keyphrases: 10,
            preserve_document_order: true,
            include_table_text: false,
        }
    }
}

// ============================================================================
// Report Structures
// ============================================================================

/// Candidate sentence node inside the document graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentenceNode {
    pub id: usize,
    pub section_idx: usize,
    pub paragraph_idx: usize,
    pub sentence_idx_in_para: usize,
    pub is_heading: bool,
    pub heading_level: u8,
    pub is_section_lead: bool,
    pub position_ratio: f64,
    pub text: String,
    pub tokens: Vec<String>,
}

/// Selected extractive summary sentence with full score decomposition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RankedSentence {
    pub sentence_id: usize,
    pub section_idx: usize,
    pub paragraph_idx: usize,
    pub text: String,
    pub textrank_score: f64,
    pub position_boost: f64,
    pub heading_boost: f64,
    pub combined_score: f64,
    pub mmr_score: f64,
    /// 1-based rank assigned during greedy MMR selection.
    pub selection_rank: usize,
    pub matched_keywords: Vec<String>,
}

/// Ranked unigram keyword extracted via co-occurrence TextRank + TF-IDF.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedKeyword {
    pub term: String,
    pub score: f64,
    pub tf: usize,
    pub df: usize,
    pub idf: f64,
    pub textrank_weight: f64,
    pub in_title_or_heading: bool,
    pub is_korean: bool,
}

/// Ranked multi-word noun-phrase keyphrase.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedKeyphrase {
    pub phrase: String,
    pub score: f64,
    pub frequency: usize,
    pub token_count: usize,
    pub is_korean: bool,
}

/// Convergence & topology telemetry for the TextRank / LexRank sentence graph.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryGraphStats {
    pub total_candidate_sentences: usize,
    pub edge_count: usize,
    pub avg_degree: f64,
    pub iterations_to_converge: usize,
    pub converged: bool,
    pub final_delta: f64,
    pub vocabulary_size: usize,
}

/// Complete extractive summary, keywords, keyphrases, and graph diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractiveSummaryReport {
    pub selected_sentences: Vec<RankedSentence>,
    pub summary_text: String,
    pub bullets: Vec<String>,
    pub keywords: Vec<ExtractedKeyword>,
    pub keyphrases: Vec<ExtractedKeyphrase>,
    pub graph_stats: SummaryGraphStats,
    pub compression_ratio_actual: f64,
    pub source_char_count: usize,
    pub summary_char_count: usize,
}

// ============================================================================
// Public Entry Points
// ============================================================================

/// Summarizes a [`Document`] using deterministic TextRank/LexRank + MMR and extracts bilingual
/// keywords and noun-phrase keyphrases.
pub fn summarize_document(doc: &Document, config: &SummaryConfig) -> ExtractiveSummaryReport {
    let mut title_heading_tokens: BTreeSet<String> = BTreeSet::new();
    for tok in tokenize_content_terms(&doc.summary.title) {
        title_heading_tokens.insert(tok);
    }
    for tok in tokenize_content_terms(&doc.summary.subject) {
        title_heading_tokens.insert(tok);
    }
    for tok in tokenize_content_terms(&doc.summary.keywords) {
        title_heading_tokens.insert(tok);
    }

    let mut raw_nodes: Vec<RawSentenceItem> = Vec::new();
    let mut source_char_count = 0usize;

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        let mut seen_body_in_section = false;
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let is_heading_level = detect_paragraph_heading_level(doc, p);
            let is_heading = is_heading_level > 0;
            let text = extract_paragraph_text_for_summary(p, config.include_table_text);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            source_char_count += trimmed.chars().count();

            if is_heading {
                for tok in tokenize_content_terms(trimmed) {
                    title_heading_tokens.insert(tok);
                }
            }

            let split = split_sentences_bilingual(trimmed);
            for (s_idx, sent) in split.into_iter().enumerate() {
                let non_ws = sent.chars().filter(|c| !c.is_whitespace()).count();
                if non_ws < config.min_sentence_chars && !is_heading {
                    continue;
                }
                let tokens = tokenize_content_terms(&sent);
                if tokens.is_empty() {
                    continue;
                }
                let is_section_lead = !is_heading && !seen_body_in_section;
                if !is_heading {
                    seen_body_in_section = true;
                }
                raw_nodes.push(RawSentenceItem {
                    section_idx: sec_idx,
                    paragraph_idx: p_idx,
                    sentence_idx_in_para: s_idx,
                    is_heading,
                    heading_level: is_heading_level,
                    is_section_lead,
                    text: sent,
                    tokens,
                });
            }
        }
    }

    run_extractive_pipeline(raw_nodes, &title_heading_tokens, source_char_count, config)
}

/// Summarizes raw plain text with optional title/heading hint string.
pub fn summarize_text(
    text: &str,
    title_hint: Option<&str>,
    config: &SummaryConfig,
) -> ExtractiveSummaryReport {
    let mut title_heading_tokens: BTreeSet<String> = BTreeSet::new();
    if let Some(t) = title_hint {
        for tok in tokenize_content_terms(t) {
            title_heading_tokens.insert(tok);
        }
    }

    let mut raw_nodes = Vec::new();
    let mut source_char_count = 0usize;
    let mut seen_body = false;

    for (p_idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        source_char_count += trimmed.chars().count();
        let is_heading = trimmed.starts_with('#')
            || (trimmed.chars().count() <= 45
                && !trimmed.ends_with('.')
                && !trimmed.ends_with('다')
                && !trimmed.ends_with('요')
                && looks_like_heading_prefix(trimmed));

        let cleaned_line = trimmed.trim_start_matches('#').trim();
        if is_heading {
            for tok in tokenize_content_terms(cleaned_line) {
                title_heading_tokens.insert(tok);
            }
        }

        for (s_idx, sent) in split_sentences_bilingual(cleaned_line)
            .into_iter()
            .enumerate()
        {
            let non_ws = sent.chars().filter(|c| !c.is_whitespace()).count();
            if non_ws < config.min_sentence_chars && !is_heading {
                continue;
            }
            let tokens = tokenize_content_terms(&sent);
            if tokens.is_empty() {
                continue;
            }
            let is_section_lead = !is_heading && !seen_body;
            if !is_heading {
                seen_body = true;
            }
            raw_nodes.push(RawSentenceItem {
                section_idx: 0,
                paragraph_idx: p_idx,
                sentence_idx_in_para: s_idx,
                is_heading,
                heading_level: u8::from(is_heading),
                is_section_lead,
                text: sent,
                tokens,
            });
        }
    }

    run_extractive_pipeline(raw_nodes, &title_heading_tokens, source_char_count, config)
}

// ============================================================================
// Core Pipeline
// ============================================================================

#[derive(Debug, Clone)]
struct RawSentenceItem {
    section_idx: usize,
    paragraph_idx: usize,
    sentence_idx_in_para: usize,
    is_heading: bool,
    heading_level: u8,
    is_section_lead: bool,
    text: String,
    tokens: Vec<String>,
}

fn run_extractive_pipeline(
    raw_nodes: Vec<RawSentenceItem>,
    title_heading_tokens: &BTreeSet<String>,
    source_char_count: usize,
    config: &SummaryConfig,
) -> ExtractiveSummaryReport {
    if raw_nodes.is_empty() {
        return ExtractiveSummaryReport {
            source_char_count,
            ..ExtractiveSummaryReport::default()
        };
    }

    // Separate body candidates from pure short headings (fall back to all nodes if only headings exist)
    let has_non_heading = raw_nodes.iter().any(|r| !r.is_heading);
    let filtered: Vec<RawSentenceItem> = if has_non_heading {
        raw_nodes.into_iter().filter(|r| !r.is_heading).collect()
    } else {
        raw_nodes
    };

    let n = filtered.len();
    let nodes: Vec<SentenceNode> = filtered
        .into_iter()
        .enumerate()
        .map(|(id, item)| {
            let pos_ratio = if n <= 1 {
                0.0
            } else {
                id as f64 / (n - 1) as f64
            };
            SentenceNode {
                id,
                section_idx: item.section_idx,
                paragraph_idx: item.paragraph_idx,
                sentence_idx_in_para: item.sentence_idx_in_para,
                is_heading: item.is_heading,
                heading_level: item.heading_level,
                is_section_lead: item.is_section_lead,
                position_ratio: round4(pos_ratio),
                text: item.text,
                tokens: item.tokens,
            }
        })
        .collect();

    // 1. Corpus DF / IDF & TF-IDF vectors
    let (df_map, idf_map, avg_doc_len) = compute_corpus_idf(&nodes);
    let tfidf_vecs: Vec<BTreeMap<String, f64>> = nodes
        .iter()
        .map(|node| compute_tfidf_vector(&node.tokens, &idf_map))
        .collect();

    // 2. Pairwise similarity matrix (deterministic symmetric N x N)
    let mut sim_matrix = vec![vec![0.0f64; n]; n];
    let mut edge_count = 0usize;
    let thresh = config.similarity_threshold.max(0.0);

    for i in 0..n {
        for j in (i + 1)..n {
            let sim = pairwise_sentence_similarity(
                &nodes[i].tokens,
                &nodes[j].tokens,
                &tfidf_vecs[i],
                &tfidf_vecs[j],
                &idf_map,
                avg_doc_len,
                config,
            );
            if sim >= thresh {
                sim_matrix[i][j] = sim;
                sim_matrix[j][i] = sim;
                edge_count += 1;
            }
        }
    }

    // 3. Deterministic Power-Iteration PageRank / TextRank
    let pr = run_power_iteration_pagerank(
        &sim_matrix,
        config.damping_factor,
        config.max_iterations,
        config.convergence_epsilon,
    );

    // Normalize PageRank scores to [0, 1] by dividing by max score for clean blending with biases
    let max_pr = pr.scores.iter().copied().fold(0.0f64, f64::max).max(1e-12);

    // 4. Compute position lead bias, title/heading overlap boost, and combined relevance score
    let lead_w = config.lead_bias_weight.clamp(0.0, 1.0);
    let head_w = config.heading_overlap_weight.clamp(0.0, 1.0);
    let base_w = (1.0 - 0.5 * (lead_w + head_w)).max(0.25);

    let mut pos_boosts = vec![0.0f64; n];
    let mut head_boosts = vec![0.0f64; n];
    let mut combined = vec![0.0f64; n];

    for i in 0..n {
        let tr_norm = pr.scores[i] / max_pr;
        // Exponential document-lead decay + section lead bonus
        let doc_lead = (-2.2 * nodes[i].position_ratio).exp();
        let sec_lead = if nodes[i].is_section_lead { 0.35 } else { 0.0 };
        let pos_b = (0.65 * doc_lead + sec_lead).clamp(0.0, 1.0);

        // Title & heading overlap via normalized Jaccard/IDF recall
        let head_b = compute_heading_overlap(&nodes[i].tokens, title_heading_tokens, &idf_map);

        // Soft length penalty for extremely long rambling sentences
        let char_len = nodes[i].text.chars().count();
        let len_factor = if char_len > config.max_sentence_chars {
            (config.max_sentence_chars as f64 / char_len as f64).clamp(0.55, 1.0)
        } else {
            1.0
        };

        pos_boosts[i] = pos_b;
        head_boosts[i] = head_b;
        combined[i] = ((base_w * tr_norm + lead_w * pos_b + head_w * head_b)
            / (base_w + lead_w + head_w))
            * len_factor;
    }

    // 5. Extract Keywords & Keyphrases (used both for output and sentence keyword tags)
    let keywords = extract_keywords(&nodes, &df_map, &idf_map, title_heading_tokens, config);
    let keyphrases = extract_keyphrases(&nodes, &keywords, config);
    let top_kw_set: BTreeSet<&str> = keywords.iter().map(|k| k.term.as_str()).collect();

    // 6. Determine target sentence count
    let target_k = compute_target_sentence_count(n, config);

    // 7. Maximal Marginal Relevance (MMR) greedy selection
    let selected_indices =
        select_mmr_sentences(&combined, &sim_matrix, target_k, config.mmr_lambda);

    let mut selected: Vec<RankedSentence> = selected_indices
        .into_iter()
        .enumerate()
        .map(|(sel_idx, (sent_id, mmr_score))| {
            let mut matched: Vec<String> = nodes[sent_id]
                .tokens
                .iter()
                .filter(|t| top_kw_set.contains(t.as_str()))
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            matched.truncate(6);

            RankedSentence {
                sentence_id: sent_id,
                section_idx: nodes[sent_id].section_idx,
                paragraph_idx: nodes[sent_id].paragraph_idx,
                text: nodes[sent_id].text.clone(),
                textrank_score: round4(pr.scores[sent_id]),
                position_boost: round4(pos_boosts[sent_id]),
                heading_boost: round4(head_boosts[sent_id]),
                combined_score: round4(combined[sent_id]),
                mmr_score: round4(mmr_score),
                selection_rank: sel_idx + 1,
                matched_keywords: matched,
            }
        })
        .collect();

    if config.preserve_document_order {
        selected.sort_by_key(|s| s.sentence_id);
    }

    let bullets: Vec<String> = selected.iter().map(|s| s.text.clone()).collect();
    let summary_text = bullets.join(" ");
    let summary_char_count = summary_text.chars().count();
    let compression_ratio_actual = if source_char_count > 0 {
        round4(summary_char_count as f64 / source_char_count as f64)
    } else {
        0.0
    };

    let avg_degree = if n > 0 {
        round2((2 * edge_count) as f64 / n as f64)
    } else {
        0.0
    };

    ExtractiveSummaryReport {
        selected_sentences: selected,
        summary_text,
        bullets,
        keywords,
        keyphrases,
        graph_stats: SummaryGraphStats {
            total_candidate_sentences: n,
            edge_count,
            avg_degree,
            iterations_to_converge: pr.iterations,
            converged: pr.converged,
            final_delta: pr.final_delta,
            vocabulary_size: df_map.len(),
        },
        compression_ratio_actual,
        source_char_count,
        summary_char_count,
    }
}

fn compute_target_sentence_count(candidate_count: usize, config: &SummaryConfig) -> usize {
    if candidate_count == 0 {
        return 0;
    }
    let cap = config.max_sentences.max(1);
    if let Some(ratio) = config.compression_ratio {
        let clamped = ratio.clamp(0.05, 1.0);
        let by_ratio = ((candidate_count as f64) * clamped).ceil() as usize;
        by_ratio.clamp(1, cap).min(candidate_count)
    } else {
        cap.min(candidate_count)
    }
}

// ============================================================================
// TF-IDF, BM25 & Pairwise Similarity
// ============================================================================

fn compute_corpus_idf(
    nodes: &[SentenceNode],
) -> (BTreeMap<String, usize>, BTreeMap<String, f64>, f64) {
    let n = nodes.len().max(1) as f64;
    let mut df: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_len = 0usize;

    for node in nodes {
        total_len += node.tokens.len();
        let uniq: BTreeSet<&str> = node.tokens.iter().map(String::as_str).collect();
        for tok in uniq {
            *df.entry(tok.to_string()).or_insert(0) += 1;
        }
    }

    let mut idf: BTreeMap<String, f64> = BTreeMap::new();
    for (term, &doc_freq) in &df {
        // Smoothed BM25/TF-IDF IDF >= 0.0: ln((N + 1) / (df + 0.5)) + 1.0
        let val = ((n + 1.0) / (doc_freq as f64 + 0.5)).ln() + 1.0;
        idf.insert(term.clone(), val.max(0.01));
    }

    let avg_dl = (total_len as f64 / n).max(1.0);
    (df, idf, avg_dl)
}

fn compute_tfidf_vector(tokens: &[String], idf: &BTreeMap<String, f64>) -> BTreeMap<String, f64> {
    let mut tf: BTreeMap<&str, usize> = BTreeMap::new();
    for t in tokens {
        *tf.entry(t.as_str()).or_insert(0) += 1;
    }
    let mut vec = BTreeMap::new();
    let mut norm_sq = 0.0f64;
    for (term, count) in tf {
        let w = (1.0 + (count as f64).ln()) * idf.get(term).copied().unwrap_or(1.0);
        norm_sq += w * w;
        vec.insert(term.to_string(), w);
    }
    let norm = norm_sq.sqrt();
    if norm > 1e-12 {
        for v in vec.values_mut() {
            *v /= norm;
        }
    }
    vec
}

fn tfidf_cosine(a: &BTreeMap<String, f64>, b: &BTreeMap<String, f64>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut dot = 0.0f64;
    for (k, &v) in small {
        if let Some(&w) = large.get(k) {
            dot += v * w;
        }
    }
    dot.clamp(0.0, 1.0)
}

/// Computes normalized symmetric Okapi BM25 similarity in `[0.0, 1.0]` between two token lists.
fn symmetric_bm25_similarity(
    a_tokens: &[String],
    b_tokens: &[String],
    idf: &BTreeMap<String, f64>,
    avg_dl: f64,
    k1: f64,
    b: f64,
) -> f64 {
    if a_tokens.is_empty() || b_tokens.is_empty() {
        return 0.0;
    }
    let ab = directed_bm25_normalized(a_tokens, b_tokens, idf, avg_dl, k1, b);
    let ba = directed_bm25_normalized(b_tokens, a_tokens, idf, avg_dl, k1, b);
    (0.5 * (ab + ba)).clamp(0.0, 1.0)
}

fn directed_bm25_normalized(
    query: &[String],
    doc: &[String],
    idf: &BTreeMap<String, f64>,
    avg_dl: f64,
    k1: f64,
    b: f64,
) -> f64 {
    let mut doc_tf: BTreeMap<&str, usize> = BTreeMap::new();
    for t in doc {
        *doc_tf.entry(t.as_str()).or_insert(0) += 1;
    }
    let dl = doc.len() as f64;
    let norm_denom_base = k1 * (1.0 - b + b * (dl / avg_dl.max(1.0)));

    let mut score = 0.0f64;
    let mut max_possible = 0.0f64;
    let uniq_q: BTreeSet<&str> = query.iter().map(String::as_str).collect();
    for q in uniq_q {
        let term_idf = idf.get(q).copied().unwrap_or(1.0);
        // Self-match upper bound for normalization into [0, 1]
        let self_tf = 1.0f64;
        max_possible += term_idf * (self_tf * (k1 + 1.0)) / (self_tf + norm_denom_base);
        if let Some(&cnt) = doc_tf.get(q) {
            let tf = cnt as f64;
            score += term_idf * (tf * (k1 + 1.0)) / (tf + norm_denom_base);
        }
    }
    if max_possible <= 1e-12 {
        0.0
    } else {
        (score / max_possible).clamp(0.0, 1.0)
    }
}

fn pairwise_sentence_similarity(
    a_tokens: &[String],
    b_tokens: &[String],
    a_tfidf: &BTreeMap<String, f64>,
    b_tfidf: &BTreeMap<String, f64>,
    idf: &BTreeMap<String, f64>,
    avg_dl: f64,
    config: &SummaryConfig,
) -> f64 {
    match config.similarity_metric {
        SimilarityMetric::TfIdfCosine => tfidf_cosine(a_tfidf, b_tfidf),
        SimilarityMetric::Bm25Overlap => symmetric_bm25_similarity(
            a_tokens,
            b_tokens,
            idf,
            avg_dl,
            config.bm25_k1,
            config.bm25_b,
        ),
        SimilarityMetric::HybridTfIdfBm25 => {
            let cos = tfidf_cosine(a_tfidf, b_tfidf);
            let bm25 = symmetric_bm25_similarity(
                a_tokens,
                b_tokens,
                idf,
                avg_dl,
                config.bm25_k1,
                config.bm25_b,
            );
            (0.55 * cos + 0.45 * bm25).clamp(0.0, 1.0)
        }
    }
}

fn compute_heading_overlap(
    sent_tokens: &[String],
    heading_tokens: &BTreeSet<String>,
    idf: &BTreeMap<String, f64>,
) -> f64 {
    if sent_tokens.is_empty() || heading_tokens.is_empty() {
        return 0.0;
    }
    let uniq_sent: BTreeSet<&str> = sent_tokens.iter().map(String::as_str).collect();
    let mut matched_w = 0.0f64;
    let mut sent_total_w = 0.0f64;

    for tok in &uniq_sent {
        let w = idf.get(*tok).copied().unwrap_or(1.0);
        sent_total_w += w;
        if heading_tokens.contains(*tok) {
            matched_w += w;
        }
    }

    let mut heading_total_w = 0.0f64;
    for tok in heading_tokens {
        heading_total_w += idf.get(tok.as_str()).copied().unwrap_or(1.0);
    }

    let precision = if sent_total_w <= 1e-12 {
        0.0
    } else {
        matched_w / sent_total_w
    };
    let recall = if heading_total_w <= 1e-12 {
        0.0
    } else {
        matched_w / heading_total_w
    };
    precision.max(recall).clamp(0.0, 1.0)
}

// ============================================================================
// Deterministic Power-Iteration PageRank / TextRank
// ============================================================================

/// Convergence telemetry and stationary distribution from [`run_power_iteration_pagerank`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageRankResult {
    pub scores: Vec<f64>,
    pub iterations: usize,
    pub converged: bool,
    pub final_delta: f64,
}

/// Runs deterministic weighted power-iteration PageRank on an `N x N` non-negative weight matrix.
///
/// Handles dangling nodes (rows with zero outgoing weight) by redistributing their mass uniformly,
/// guaranteeing that `scores.iter().sum() == 1.0` at every iteration.
pub fn run_power_iteration_pagerank(
    weights: &[Vec<f64>],
    damping_factor: f64,
    max_iterations: usize,
    epsilon: f64,
) -> PageRankResult {
    let n = weights.len();
    if n == 0 {
        return PageRankResult {
            scores: Vec::new(),
            iterations: 0,
            converged: true,
            final_delta: 0.0,
        };
    }
    if n == 1 {
        return PageRankResult {
            scores: vec![1.0],
            iterations: 1,
            converged: true,
            final_delta: 0.0,
        };
    }

    let d = damping_factor.clamp(0.05, 0.99);
    let eps = epsilon.max(1e-12);
    let max_iter = max_iterations.max(1);
    let inv_n = 1.0 / n as f64;

    let out_sums: Vec<f64> = weights
        .iter()
        .map(|row| row.iter().copied().sum::<f64>())
        .collect();

    let mut rank = vec![inv_n; n];
    let mut next = vec![0.0f64; n];
    let mut iterations = 0usize;
    let mut converged = false;
    let mut final_delta = 0.0f64;

    for iter in 1..=max_iter {
        iterations = iter;
        let mut dangling_mass = 0.0f64;
        for (&out_s, &r) in out_sums.iter().zip(rank.iter()) {
            if out_s <= 1e-12 {
                dangling_mass += r;
            }
        }

        let base = (1.0 - d) * inv_n + d * dangling_mass * inv_n;
        next.fill(base);

        for ((&denom, &r), row) in out_sums.iter().zip(rank.iter()).zip(weights.iter()) {
            if denom <= 1e-12 {
                continue;
            }
            let contrib_scale = d * r / denom;
            for (slot, &w_ji) in next.iter_mut().zip(row.iter()) {
                if w_ji > 0.0 {
                    *slot += contrib_scale * w_ji;
                }
            }
        }

        // Normalize for floating-point drift & compute L1 delta
        let sum: f64 = next.iter().sum();
        if sum > 1e-12 {
            for v in &mut next {
                *v /= sum;
            }
        }

        let delta: f64 = rank
            .iter()
            .zip(next.iter())
            .map(|(a, b)| (a - b).abs())
            .sum();
        final_delta = delta;
        rank.copy_from_slice(&next);

        if delta < eps {
            converged = true;
            break;
        }
    }

    PageRankResult {
        scores: rank,
        iterations,
        converged,
        final_delta,
    }
}

// ============================================================================
// Maximal Marginal Relevance (MMR) Redundancy-Penalized Selection
// ============================================================================

fn select_mmr_sentences(
    relevance: &[f64],
    sim_matrix: &[Vec<f64>],
    target_k: usize,
    lambda: f64,
) -> Vec<(usize, f64)> {
    let n = relevance.len();
    if n == 0 || target_k == 0 {
        return Vec::new();
    }
    let lam = lambda.clamp(0.0, 1.0);
    let mut chosen: Vec<(usize, f64)> = Vec::with_capacity(target_k.min(n));
    let mut chosen_flags = vec![false; n];

    for _ in 0..target_k.min(n) {
        let mut best_idx: Option<usize> = None;
        let mut best_score = f64::NEG_INFINITY;

        for i in 0..n {
            if chosen_flags[i] {
                continue;
            }
            let max_sim_to_chosen = if chosen.is_empty() {
                0.0
            } else {
                chosen
                    .iter()
                    .map(|&(c_idx, _)| sim_matrix[i][c_idx])
                    .fold(0.0f64, f64::max)
            };
            let mmr = lam * relevance[i] - (1.0 - lam) * max_sim_to_chosen;

            let is_better = match best_idx {
                None => true,
                Some(prev) => {
                    // Deterministic tie-breaking: prefer higher MMR, then lower sentence_id
                    if (mmr - best_score).abs() > 1e-12 {
                        mmr > best_score
                    } else {
                        i < prev
                    }
                }
            };
            if is_better {
                best_score = mmr;
                best_idx = Some(i);
            }
        }

        if let Some(idx) = best_idx {
            chosen_flags[idx] = true;
            chosen.push((idx, best_score));
        } else {
            break;
        }
    }

    chosen
}

// ============================================================================
// Bilingual Keyword & Noun-Phrase Keyphrase Extraction
// ============================================================================

fn extract_keywords(
    nodes: &[SentenceNode],
    df_map: &BTreeMap<String, usize>,
    idf_map: &BTreeMap<String, f64>,
    title_heading_tokens: &BTreeSet<String>,
    config: &SummaryConfig,
) -> Vec<ExtractedKeyword> {
    if nodes.is_empty() || config.top_k_keywords == 0 {
        return Vec::new();
    }

    // Collect global TF and deterministic vocabulary index
    let mut tf_map: BTreeMap<String, usize> = BTreeMap::new();
    for node in nodes {
        for tok in &node.tokens {
            *tf_map.entry(tok.clone()).or_insert(0) += 1;
        }
    }

    // Cap co-occurrence graph vocabulary to top 160 terms by TF*IDF to keep O(V^2) fast & bounded
    let mut vocab_scored: Vec<(String, f64)> = tf_map
        .iter()
        .map(|(term, &tf)| {
            let idf = idf_map.get(term).copied().unwrap_or(1.0);
            (term.clone(), (1.0 + (tf as f64).ln()) * idf)
        })
        .collect();
    vocab_scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    vocab_scored.truncate(160);

    let vocab: Vec<String> = vocab_scored.into_iter().map(|(t, _)| t).collect();
    let v_len = vocab.len();
    if v_len == 0 {
        return Vec::new();
    }

    let vocab_index: BTreeMap<&str, usize> = vocab
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    // Build symmetric sliding-window (radius 4) word co-occurrence graph
    let mut cooccur = vec![vec![0.0f64; v_len]; v_len];
    let window = 4usize;

    for node in nodes {
        let idxs: Vec<Option<usize>> = node
            .tokens
            .iter()
            .map(|t| vocab_index.get(t.as_str()).copied())
            .collect();
        for (i, &maybe_u) in idxs.iter().enumerate() {
            let Some(u) = maybe_u else {
                continue;
            };
            let end = (i + window).min(idxs.len());
            for (offset, maybe_v) in idxs[(i + 1)..end].iter().enumerate() {
                let Some(v) = *maybe_v else {
                    continue;
                };
                if u != v {
                    // Closer co-occurring terms get stronger weight (1 / distance)
                    let dist_w = 1.0 / (offset + 1) as f64;
                    cooccur[u][v] += dist_w;
                    cooccur[v][u] += dist_w;
                }
            }
        }
    }

    let word_pr = run_power_iteration_pagerank(&cooccur, 0.85, 60, 1e-6);
    let max_wpr = word_pr
        .scores
        .iter()
        .copied()
        .fold(0.0f64, f64::max)
        .max(1e-12);

    let mut keywords: Vec<ExtractedKeyword> = Vec::with_capacity(v_len);
    for (idx, term) in vocab.iter().enumerate() {
        let tf = tf_map.get(term).copied().unwrap_or(0);
        let df = df_map.get(term).copied().unwrap_or(0);
        let idf = idf_map.get(term).copied().unwrap_or(1.0);
        let tr_norm = word_pr.scores[idx] / max_wpr;
        let in_heading = title_heading_tokens.contains(term);
        let heading_mult = if in_heading { 1.30 } else { 1.0 };
        let tfidf_part = (1.0 + (tf as f64).ln()) * idf;
        let combined = (0.55 * tr_norm + 0.45 * (tfidf_part / (tfidf_part + 2.5))) * heading_mult;
        let is_korean = term.chars().any(|c| is_hangul_syllable(c) || is_hanja(c));

        keywords.push(ExtractedKeyword {
            term: term.clone(),
            score: round4(combined),
            tf,
            df,
            idf: round3(idf),
            textrank_weight: round4(word_pr.scores[idx]),
            in_title_or_heading: in_heading,
            is_korean,
        });
    }

    keywords.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.tf.cmp(&a.tf))
            .then_with(|| a.term.cmp(&b.term))
    });
    keywords.truncate(config.top_k_keywords);
    keywords
}

fn extract_keyphrases(
    nodes: &[SentenceNode],
    keywords: &[ExtractedKeyword],
    config: &SummaryConfig,
) -> Vec<ExtractedKeyphrase> {
    if nodes.is_empty() || config.top_k_keyphrases == 0 {
        return Vec::new();
    }

    let kw_scores: BTreeMap<&str, f64> = keywords
        .iter()
        .map(|k| (k.term.as_str(), k.score))
        .collect();

    let mut phrase_counts: BTreeMap<String, (usize, usize, f64, bool)> = BTreeMap::new();

    for node in nodes {
        let chunks = extract_noun_phrase_chunks(&node.text);
        for chunk in chunks {
            let n_toks = chunk.len();
            if n_toks < 2 {
                continue;
            }
            // Generate contiguous 2-gram and 3-gram noun phrases within each chunk
            for span in 2..=3.min(n_toks) {
                for win in chunk.windows(span) {
                    // Reject phrases with identical adjacent tokens
                    if win.windows(2).any(|p| p[0] == p[1]) {
                        continue;
                    }
                    let phrase = win.join(" ");
                    let token_score_sum: f64 = win
                        .iter()
                        .map(|t| kw_scores.get(t.as_str()).copied().unwrap_or(0.15))
                        .sum();
                    let is_ko = phrase.chars().any(|c| is_hangul_syllable(c) || is_hanja(c));
                    let entry =
                        phrase_counts
                            .entry(phrase)
                            .or_insert((0, span, token_score_sum, is_ko));
                    entry.0 += 1;
                }
            }
        }
    }

    let mut candidates: Vec<ExtractedKeyphrase> = phrase_counts
        .into_iter()
        .map(|(phrase, (freq, tok_count, base_score, is_korean))| {
            // Boost recurring phrases and slightly reward informative 2-3 word phrases
            let freq_boost = 1.0 + (freq as f64).ln();
            let length_norm = (tok_count as f64).sqrt();
            let score = (base_score / length_norm) * freq_boost;
            ExtractedKeyphrase {
                phrase,
                score: round4(score),
                frequency: freq,
                token_count: tok_count,
                is_korean,
            }
        })
        .collect();

    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.frequency.cmp(&a.frequency))
            .then_with(|| a.phrase.cmp(&b.phrase))
    });

    // Sub-phrase absorption: avoid returning both "문서 가독성 분석" and "가독성 분석" if the
    // shorter phrase never appears independently outside the longer higher-scored phrase.
    let mut final_phrases: Vec<ExtractedKeyphrase> = Vec::new();
    for cand in candidates {
        let absorbed = final_phrases
            .iter()
            .any(|kept| kept.phrase.contains(&cand.phrase) && kept.frequency >= cand.frequency);
        if !absorbed {
            final_phrases.push(cand);
            if final_phrases.len() >= config.top_k_keyphrases {
                break;
            }
        }
    }

    final_phrases
}

/// Splits a sentence into contiguous content-word chunks (breaking on stopwords and punctuation)
/// for noun-phrase candidate generation (RAKE/TextRank style).
fn extract_noun_phrase_chunks(sentence: &str) -> Vec<Vec<String>> {
    let mut chunks = Vec::new();
    let mut current: Vec<String> = Vec::new();

    for raw in sentence.split_whitespace() {
        let has_hard_punct_after = raw.ends_with(|c: char| {
            matches!(c, ',' | ';' | ':' | '.' | '!' | '?' | ')' | ']' | '·' | '/')
        });
        let cleaned = raw.trim_matches(|c: char| {
            c.is_ascii_punctuation()
                || matches!(
                    c,
                    '“' | '”' | '‘' | '’' | '「' | '」' | '《' | '》' | '·' | '※' | '•'
                )
        });
        if cleaned.is_empty() {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            continue;
        }
        let norm = normalize_content_term(cleaned);
        if let Some(term) = norm {
            current.push(term);
        } else if !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
        }

        if has_hard_punct_after && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
        }
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

// ============================================================================
// Bilingual Tokenizer, Stemmer & Stopwords
// ============================================================================

const ENGLISH_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "being", "but", "by", "can", "could", "did",
    "do", "does", "doing", "done", "each", "for", "from", "had", "has", "have", "having", "he",
    "her", "here", "hers", "him", "his", "how", "if", "in", "into", "is", "it", "its", "just",
    "may", "might", "more", "most", "must", "no", "nor", "not", "now", "of", "on", "only", "or",
    "other", "our", "out", "over", "own", "same", "shall", "she", "should", "so", "some", "such",
    "than", "that", "the", "their", "them", "then", "there", "these", "they", "this", "those",
    "through", "to", "too", "under", "up", "very", "was", "we", "were", "what", "when", "where",
    "which", "while", "who", "whom", "why", "will", "with", "would", "you", "your",
];

const KOREAN_STOPWORDS: &[&str] = &[
    "그리고",
    "그러나",
    "하지만",
    "또한",
    "또는",
    "및",
    "등",
    "등의",
    "등을",
    "등은",
    "등이",
    "위해",
    "위한",
    "대해",
    "대한",
    "통해",
    "통한",
    "따라",
    "따른",
    "관한",
    "관련",
    "경우",
    "때문",
    "때문에",
    "이상",
    "이하",
    "이내",
    "이후",
    "이전",
    "현재",
    "최근",
    "매우",
    "가장",
    "모든",
    "각각",
    "해당",
    "본",
    "동",
    "그",
    "이",
    "저",
    "것",
    "수",
    "때",
    "중",
    "내",
    "간",
    "있는",
    "있다",
    "있습니다",
    "없는",
    "없다",
    "없습니다",
    "하는",
    "한다",
    "합니다",
    "했다",
    "하였다",
    "되는",
    "된다",
    "됩니다",
    "되었다",
    "됐다",
    "이다",
    "입니다",
    "있으며",
    "하며",
    "되며",
    "이고",
    "하고",
    "되고",
    "있고",
    "있어",
    "하여",
    "되어",
    "같은",
    "같이",
    "함께",
    "이미",
    "다시",
    "더욱",
    "특히",
    "다만",
    "즉",
    "예",
    "예를",
    "통하여",
    "위하여",
    "대하여",
];

/// Tokenizes text into normalized, stopword-filtered content terms for bilingual TextRank/BM25.
pub fn tokenize_content_terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();

    for ch in text.chars() {
        if is_hangul_syllable(ch) || is_hanja(ch) || ch.is_ascii_alphanumeric() {
            buf.push(ch);
        } else if !buf.is_empty() {
            if let Some(norm) = normalize_content_term(&buf) {
                out.push(norm);
            }
            buf.clear();
        }
    }
    if !buf.is_empty()
        && let Some(norm) = normalize_content_term(&buf)
    {
        out.push(norm);
    }
    out
}

fn normalize_content_term(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }

    let has_ko = trimmed
        .chars()
        .any(|c| is_hangul_syllable(c) || is_hanja(c));

    if has_ko {
        let stripped = strip_korean_verb_or_josa(trimmed);
        if stripped.chars().count() < 2 || KOREAN_STOPWORDS.contains(&stripped.as_str()) {
            return None;
        }
        return Some(stripped);
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.len() < 2 || ENGLISH_STOPWORDS.contains(&lower.as_str()) {
        return None;
    }
    let stemmed = light_english_stem(&lower);
    if stemmed.len() < 2 || ENGLISH_STOPWORDS.contains(&stemmed.as_str()) {
        return None;
    }
    Some(stemmed)
}

fn strip_korean_verb_or_josa(tok: &str) -> String {
    // Strip common predicate endings first (e.g., `분석합니다` -> `분석`, `검증한다` -> `검증`)
    const VERB_ENDINGS: &[&str] = &[
        "하였습니다",
        "되었습니다",
        "합니다",
        "됩니다",
        "입니다",
        "습니다",
        "한다",
        "된다",
        "했다",
        "됐다",
        "하였다",
        "되었다",
        "하는",
        "되는",
        "하고",
        "되고",
        "하여",
        "되어",
        "하며",
        "되며",
        "해야",
        "된다면",
        "한다며",
    ];
    for end in VERB_ENDINGS {
        if let Some(stem) = tok.strip_suffix(end)
            && stem.chars().count() >= 2
        {
            return stem.to_string();
        }
    }
    strip_common_korean_josa(tok)
}

fn light_english_stem(word: &str) -> String {
    if word.len() <= 4 {
        return word.to_string();
    }
    if let Some(stem) = word.strip_suffix("ies")
        && stem.len() >= 2
    {
        return format!("{stem}y");
    }
    for suf in ["ing", "ed", "es", "ly"] {
        if let Some(stem) = word.strip_suffix(suf)
            && stem.len() >= 3
        {
            return stem.to_string();
        }
    }
    if word.ends_with('s') && !word.ends_with("ss") && !word.ends_with("us") && word.len() >= 4 {
        return word[..word.len() - 1].to_string();
    }
    word.to_string()
}

// ============================================================================
// Document Structure Helpers
// ============================================================================

fn detect_paragraph_heading_level(doc: &Document, p: &Paragraph) -> u8 {
    let ps = doc.doc_info.para_shape(p.para_shape_id);
    if ps.heading_kind == HeadingKind::Outline {
        return ps.heading_level.saturating_add(1).min(6);
    }
    if let Some(style) = doc.doc_info.styles.iter().find(|s| s.id == p.style_id) {
        let lower_en = style.english_name.to_ascii_lowercase();
        let lower_ko = style.name.as_str();
        if lower_en.starts_with("heading")
            || lower_en.starts_with("outline")
            || lower_en.contains("title")
            || lower_ko.contains("개요")
            || lower_ko.contains("제목")
        {
            return 1;
        }
    }
    // Heuristic: short bold >= 13pt standalone paragraph is a heading
    let text = p.plain_text();
    let trimmed = text.trim();
    if !trimmed.is_empty() && trimmed.chars().count() <= 60 {
        let mut max_pt = 0.0f64;
        let mut all_bold = true;
        let mut has_text_run = false;
        for run in &p.runs {
            if !run.text.trim().is_empty() {
                has_text_run = true;
                let cs = doc.doc_info.char_shape(run.char_shape_id);
                max_pt = max_pt.max(cs.base_size.to_pt());
                if !cs.bold {
                    all_bold = false;
                }
            }
        }
        if has_text_run && (max_pt >= 14.0 || (all_bold && max_pt >= 12.0)) {
            return if max_pt >= 16.0 { 1 } else { 2 };
        }
    }
    0
}

fn extract_paragraph_text_for_summary(p: &Paragraph, include_tables: bool) -> String {
    let mut out = String::new();
    for run in &p.runs {
        if !run.text.is_empty() {
            out.push_str(&run.text);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) if !f.text.is_empty() => out.push_str(&f.text),
                InlineControl::Tab => out.push(' '),
                InlineControl::LineBreak => out.push(' '),
                InlineControl::TextBox(tb) => {
                    for cp in &tb.paragraphs {
                        let t = cp.plain_text();
                        if !t.is_empty() {
                            if !out.is_empty() {
                                out.push(' ');
                            }
                            out.push_str(&t);
                        }
                    }
                }
                InlineControl::Table(tbl) if include_tables => {
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            let t = cell.plain_text();
                            if !t.is_empty() {
                                if !out.is_empty() {
                                    out.push(' ');
                                }
                                out.push_str(&t);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn looks_like_heading_prefix(s: &str) -> bool {
    let t = s.trim();
    if t.starts_with("제") && (t.contains("장") || t.contains("절")) {
        return true;
    }
    for prefix in [
        "I.", "II.", "III.", "IV.", "V.", "1.", "2.", "3.", "4.", "5.",
    ] {
        if t.starts_with(prefix) {
            return true;
        }
    }
    false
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
