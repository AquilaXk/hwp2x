//! Layout-Aware & Token-Budget-Aware Hierarchical RAG Chunker.
//!
//! Splits a [`Document`] into retrieval-ready [`RagChunk`]s while preserving
//! document layout semantics:
//! - Accurate CJK/Korean (~1.5 chars/token) + Latin/ASCII (~4 chars/token) token estimation.
//! - Atomic table and equation preservation (never splits mid-equation or mid-table
//!   when the object fits within `max_tokens`).
//! - Mega-table row splitting with automatic header-row repetition in every chunk.
//! - Configurable sentence-level overlap across consecutive prose chunks.
//! - Automatic heading breadcrumb injection (`"제2장 계약조건 > 제5조 대금지급"`).
//! - Deterministic FIPS 180-4 SHA-256 [`ChunkId`] and JSONL export.
//!
//! 100% WASM-safe and deterministic.

use crate::document_core::rag::outline_tree::{
    DocumentOutlineTree, OutlineOptions, build_outline_tree_with_options,
};
use crate::document_core::rag::table_linearize::{
    LinearizeFormat, LinearizeOptions, ResolvedTableGrid, linearize_resolved,
    linearize_table_with_options,
};
use crate::model::{Document, InlineControl, Paragraph, Table};
use crate::paint::{sha256, sha256_hex};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Deterministic 64-hex-character SHA-256 identifier for a [`RagChunk`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChunkId(pub String);

impl ChunkId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChunkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Logical character span inside a [`Document`] traced back from a [`RagChunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSpan {
    pub section_idx: usize,
    pub para_idx: usize,
    /// Inclusive Unicode scalar (`char`) start offset within the paragraph's `plain_text()`.
    pub char_start: usize,
    /// Exclusive Unicode scalar (`char`) end offset within the paragraph's `plain_text()`.
    pub char_end: usize,
}

impl SourceSpan {
    pub const fn new(
        section_idx: usize,
        para_idx: usize,
        char_start: usize,
        char_end: usize,
    ) -> Self {
        Self {
            section_idx,
            para_idx,
            char_start,
            char_end,
        }
    }
}

/// Structural classification of a [`RagChunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ChunkKind {
    /// Regular heading/body prose paragraphs.
    Prose,
    /// A single atomic table preserved intact.
    Table,
    /// One row-slice of a mega-table split across multiple chunks with repeated headers.
    TablePart {
        part_index: usize,
        total_parts: usize,
    },
    /// A standalone atomic equation block.
    Equation,
    /// Combined prose plus inline/adjacent atomic blocks (table/equation).
    Mixed,
}

/// Configuration for [`chunk_document`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkOptions {
    /// Soft maximum token budget per chunk (default `512`).
    pub max_tokens: usize,
    /// Number of trailing sentences carried over into the next prose chunk (default `1`).
    pub overlap_sentences: usize,
    /// Prepend active heading breadcrumb (e.g. `"[제2장 계약조건 > 제5조 대금지급]\n"`) to chunk text.
    pub inject_breadcrumbs: bool,
    /// Separator used inside heading breadcrumbs (default `" > "`).
    pub breadcrumb_separator: String,
    /// Flush current chunk whenever a new heading section starts (default `true`).
    pub respect_section_boundaries: bool,
    /// Repeat table header rows on every chunk when splitting a mega-table (default `true`).
    pub repeat_table_headers: bool,
    /// Serialization format used for tables embedded in chunks (default `Markdown`).
    pub table_format: LinearizeFormat,
    /// Fine-grained table linearizer options.
    pub table_options: LinearizeOptions,
    /// Fine-grained outline tree detection options.
    pub outline_options: OutlineOptions,
}

impl Default for ChunkOptions {
    fn default() -> Self {
        Self {
            max_tokens: 512,
            overlap_sentences: 1,
            inject_breadcrumbs: true,
            breadcrumb_separator: " > ".to_string(),
            respect_section_boundaries: true,
            repeat_table_headers: true,
            table_format: LinearizeFormat::Markdown,
            table_options: LinearizeOptions::default(),
            outline_options: OutlineOptions::default(),
        }
    }
}

/// A single retrieval-ready hierarchical chunk produced by [`chunk_document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RagChunk {
    /// Deterministic SHA-256 chunk identifier.
    pub id: ChunkId,
    /// 0-based sequential chunk index in document order.
    pub chunk_index: usize,
    /// Structural kind of this chunk.
    pub kind: ChunkKind,
    /// Active heading hierarchy from root to immediate section.
    pub breadcrumb: Vec<String>,
    /// Joined breadcrumb string (e.g. `"제2장 계약조건 > 제5조 대금지급"`).
    pub breadcrumb_path: String,
    /// Full chunk text (including injected heading breadcrumb when enabled).
    pub text: String,
    /// Underlying chunk content without the injected breadcrumb header line.
    pub raw_text: String,
    /// Estimated token count of `text` using [`estimate_tokens`].
    pub token_estimate: usize,
    /// Primary section index of this chunk.
    pub section_idx: usize,
    /// Inclusive first paragraph index contributing to this chunk.
    pub para_start: usize,
    /// Inclusive last paragraph index contributing to this chunk.
    pub para_end: usize,
    /// Exact logical source spans for visual citation grounding.
    pub spans: Vec<SourceSpan>,
    /// True if this chunk begins with overlap sentences carried from the preceding chunk.
    pub has_overlap: bool,
    /// True if this chunk is a split mega-table slice containing repeated header rows.
    pub table_header_repeated: bool,
    /// Additional structured metadata (e.g. document title, table format, table ID).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// Estimates LLM token count accurately for mixed Korean/CJK and Latin/ASCII text.
///
/// Calibration:
/// - Hangul syllables, Jamo, CJK ideographs, Hiragana/Katakana: ~1.5 chars/token.
/// - ASCII / Latin / digits / whitespace / punctuation: ~4.0 chars/token.
///
/// Empty or whitespace-only text returns `0`; any non-empty text returns at least `1`.
pub fn estimate_tokens(text: &str) -> usize {
    if text.trim().is_empty() {
        return 0;
    }
    let mut cjk_chars = 0usize;
    let mut other_chars = 0usize;
    for ch in text.chars() {
        if is_cjk_or_hangul(ch) {
            cjk_chars += 1;
        } else {
            other_chars += 1;
        }
    }
    let tokens = (cjk_chars as f64 / 1.5) + (other_chars as f64 / 4.0);
    (tokens.ceil() as usize).max(1)
}

fn is_cjk_or_hangul(ch: char) -> bool {
    let cp = ch as u32;
    (0xAC00..=0xD7A3).contains(&cp) // Hangul Syllables
        || (0x1100..=0x11FF).contains(&cp) // Hangul Jamo
        || (0x3130..=0x318F).contains(&cp) // Hangul Compatibility Jamo
        || (0xA960..=0xA97F).contains(&cp) // Hangul Jamo Extended-A
        || (0xD7B0..=0xD7FF).contains(&cp) // Hangul Jamo Extended-B
        || (0x4E00..=0x9FFF).contains(&cp) // CJK Unified Ideographs
        || (0x3400..=0x4DBF).contains(&cp) // CJK Unified Ideographs Extension A
        || (0x3040..=0x30FF).contains(&cp) // Hiragana & Katakana
        || (0x3000..=0x303F).contains(&cp) // CJK Symbols & Punctuation
        || (0xFF00..=0xFFEF).contains(&cp) // Halfwidth & Fullwidth Forms
}

/// Splits text into sentences preserving exact Unicode `char` start/end offsets within `text`.
///
/// Handles Korean (`다.`, `요.`, `함.`, `음.`, `니다.`) and English/Latin sentence boundaries
/// while avoiding false breaks on decimals (`3.14`), abbreviations (`Dr.`, `e.g.`),
/// Korean numbering prefixes (`1. `, `가. `), and inline equations (`$$ ... $$`).
pub fn split_sentences_with_offsets(text: &str) -> Vec<(String, usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_equation = false;

    while i < chars.len() {
        // Track `$$ ... $$` inline equation spans so we never split mid-equation.
        if i + 1 < chars.len() && chars[i] == '$' && chars[i + 1] == '$' {
            in_equation = !in_equation;
            i += 2;
            continue;
        }
        if in_equation {
            i += 1;
            continue;
        }

        let ch = chars[i];
        let is_cjk_end = matches!(ch, '。' | '！' | '？');
        let is_ascii_end = matches!(ch, '.' | '!' | '?');

        if is_cjk_end || is_ascii_end {
            let next_is_boundary = i + 1 >= chars.len()
                || chars[i + 1].is_whitespace()
                || matches!(chars[i + 1], '"' | '\'' | ')' | ']' | '」' | '』' | '”');

            let is_false_period = if ch == '.' {
                // Decimal number (e.g. 3.14)
                let prev_digit = i > 0 && chars[i - 1].is_ascii_digit();
                let next_digit = i + 1 < chars.len() && chars[i + 1].is_ascii_digit();
                // List prefix right at start of sentence (e.g. "1. 개요", "가. 배경")
                let seg_len = i - start;
                let looks_like_list_marker = seg_len <= 3
                    && chars[start..i].iter().all(|c| {
                        c.is_ascii_digit()
                            || matches!(
                                c,
                                '가' | '나'
                                    | '다'
                                    | '라'
                                    | '마'
                                    | '바'
                                    | '사'
                                    | '아'
                                    | '자'
                                    | '차'
                                    | '카'
                                    | '타'
                                    | '파'
                                    | '하'
                            )
                    });
                // Common Latin abbreviations
                let abbrev = is_latin_abbreviation(&chars, start, i);
                (prev_digit && next_digit) || looks_like_list_marker || abbrev
            } else {
                false
            };

            if next_is_boundary && !is_false_period {
                // Include any closing quote/bracket immediately after punctuation.
                let mut end = i + 1;
                while end < chars.len()
                    && matches!(chars[end], '"' | '\'' | ')' | ']' | '」' | '』' | '”')
                {
                    end += 1;
                }
                push_trimmed_slice(&chars, start, end, &mut out);
                // Advance past separating whitespace.
                while end < chars.len() && chars[end].is_whitespace() {
                    end += 1;
                }
                start = end;
                i = end;
                continue;
            }
        }
        i += 1;
    }

    if start < chars.len() {
        push_trimmed_slice(&chars, start, chars.len(), &mut out);
    }

    out
}

fn push_trimmed_slice(
    chars: &[char],
    mut lo: usize,
    mut hi: usize,
    out: &mut Vec<(String, usize, usize)>,
) {
    while lo < hi && chars[lo].is_whitespace() {
        lo += 1;
    }
    while hi > lo && chars[hi - 1].is_whitespace() {
        hi -= 1;
    }
    if lo < hi {
        let s: String = chars[lo..hi].iter().collect();
        out.push((s, lo, hi));
    }
}

fn is_latin_abbreviation(chars: &[char], seg_start: usize, dot_idx: usize) -> bool {
    let mut w_start = dot_idx;
    while w_start > seg_start && chars[w_start - 1].is_ascii_alphabetic() {
        w_start -= 1;
    }
    let word: String = chars[w_start..dot_idx]
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        word.as_str(),
        "mr" | "mrs"
            | "ms"
            | "dr"
            | "prof"
            | "inc"
            | "ltd"
            | "co"
            | "vs"
            | "etc"
            | "e"
            | "g"
            | "i"
            | "no"
            | "fig"
            | "sec"
            | "art"
    )
}

#[derive(Debug, Clone)]
struct Piece {
    text: String,
    span: SourceSpan,
    is_table: bool,
    is_equation: bool,
    is_heading: bool,
}

#[derive(Debug, Default)]
struct ChunkAccumulator {
    pieces: Vec<Piece>,
    breadcrumb: Vec<String>,
    breadcrumb_path: String,
    has_overlap: bool,
}

impl ChunkAccumulator {
    fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    fn raw_text(&self) -> String {
        self.pieces
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn rendered_text(&self, inject_breadcrumbs: bool) -> String {
        let body = self.raw_text();
        if inject_breadcrumbs && !self.breadcrumb_path.is_empty() {
            format!("[{}]\n{body}", self.breadcrumb_path)
        } else {
            body
        }
    }

    fn token_count(&self, inject_breadcrumbs: bool) -> usize {
        estimate_tokens(&self.rendered_text(inject_breadcrumbs))
    }

    fn trailing_overlap_pieces(
        &self,
        overlap_sentences: usize,
        max_overlap_tokens: usize,
    ) -> Vec<Piece> {
        if overlap_sentences == 0 || max_overlap_tokens == 0 {
            return Vec::new();
        }
        // Only carry overlap from non-table, non-equation prose pieces.
        let mut sentences: Vec<Piece> = Vec::new();
        for p in &self.pieces {
            if p.is_table || p.is_equation || p.is_heading {
                continue;
            }
            for (sent, rel_lo, rel_hi) in split_sentences_with_offsets(&p.text) {
                sentences.push(Piece {
                    text: sent,
                    span: SourceSpan::new(
                        p.span.section_idx,
                        p.span.para_idx,
                        p.span.char_start + rel_lo,
                        p.span.char_start + rel_hi,
                    ),
                    is_table: false,
                    is_equation: false,
                    is_heading: false,
                });
            }
        }

        let mut selected: Vec<Piece> = Vec::new();
        let mut used_tokens = 0usize;
        for piece in sentences.into_iter().rev().take(overlap_sentences) {
            let t = estimate_tokens(&piece.text);
            if used_tokens + t > max_overlap_tokens {
                break;
            }
            used_tokens += t;
            selected.push(piece);
        }
        selected.reverse();
        selected
    }
}

/// Chunks `doc` into layout-aware, token-budgeted [`RagChunk`]s.
pub fn chunk_document(doc: &Document, opts: &ChunkOptions) -> Vec<RagChunk> {
    let mut outline_opts = opts.outline_options.clone();
    outline_opts.breadcrumb_separator = opts.breadcrumb_separator.clone();
    let outline = build_outline_tree_with_options(doc, &outline_opts);
    chunk_document_with_outline(doc, &outline, opts)
}

/// Chunks `doc` using a precomputed [`DocumentOutlineTree`].
pub fn chunk_document_with_outline(
    doc: &Document,
    outline: &DocumentOutlineTree,
    opts: &ChunkOptions,
) -> Vec<RagChunk> {
    let max_tokens = opts.max_tokens.max(16);
    let doc_title = {
        let t = doc.summary.title.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    };

    let mut chunks: Vec<RagChunk> = Vec::new();
    let mut acc = ChunkAccumulator::default();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let breadcrumb = outline.breadcrumb_for(s_idx, p_idx);
            let breadcrumb_path = breadcrumb.join(&opts.breadcrumb_separator);
            let is_heading = outline.is_heading(s_idx, p_idx);

            // Respect heading section boundaries by flushing pending chunk when a new heading starts.
            if is_heading && opts.respect_section_boundaries && !acc.is_empty() {
                flush_accumulator(&mut acc, &mut chunks, opts, doc_title.as_deref());
            }

            if acc.is_empty() {
                acc.breadcrumb = breadcrumb.clone();
                acc.breadcrumb_path = breadcrumb_path.clone();
            }

            let tables: Vec<&Table> = para.tables().collect();
            let equations = extract_equations(para);
            let para_text = para.plain_text();
            let para_char_len = para_text.chars().count();

            // Case 1: Paragraph embeds one or more tables.
            if !tables.is_empty() {
                // If paragraph also carries leading prose runs alongside the table, emit prose first.
                let pure_text = extract_non_object_text(para);
                if !pure_text.is_empty() {
                    let span = SourceSpan::new(s_idx, p_idx, 0, para_char_len);
                    append_prose_block(
                        &mut acc,
                        &mut chunks,
                        &pure_text,
                        span,
                        &breadcrumb,
                        &breadcrumb_path,
                        false,
                        max_tokens,
                        opts,
                        doc_title.as_deref(),
                    );
                }

                for tbl in tables {
                    append_table_block(
                        &mut acc,
                        &mut chunks,
                        tbl,
                        SourceSpan::new(s_idx, p_idx, 0, para_char_len),
                        &breadcrumb,
                        &breadcrumb_path,
                        max_tokens,
                        opts,
                        doc_title.as_deref(),
                    );
                }
                continue;
            }

            // Case 2: Standalone equation paragraph (keep 100% atomic).
            if !equations.is_empty() && extract_non_object_text(para).is_empty() {
                let eq_text = equations
                    .iter()
                    .map(|script| format!("$$ {} $$", script.trim()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let span = SourceSpan::new(s_idx, p_idx, 0, para_char_len);
                append_atomic_equation(
                    &mut acc,
                    &mut chunks,
                    eq_text,
                    span,
                    &breadcrumb,
                    &breadcrumb_path,
                    max_tokens,
                    opts,
                    doc_title.as_deref(),
                );
                continue;
            }

            // Case 3: Regular prose / heading / inline-equation paragraph.
            let formatted = format_prose_paragraph(para);
            if formatted.trim().is_empty() {
                continue;
            }
            let span = SourceSpan::new(s_idx, p_idx, 0, para_char_len);
            append_prose_block(
                &mut acc,
                &mut chunks,
                &formatted,
                span,
                &breadcrumb,
                &breadcrumb_path,
                is_heading,
                max_tokens,
                opts,
                doc_title.as_deref(),
            );
        }
    }

    if !acc.is_empty() {
        flush_accumulator(&mut acc, &mut chunks, opts, doc_title.as_deref());
    }

    chunks
}

fn breadcrumb_overhead_tokens(breadcrumb_path: &str, inject_breadcrumbs: bool) -> usize {
    if inject_breadcrumbs && !breadcrumb_path.is_empty() {
        estimate_tokens(&format!("[{breadcrumb_path}]\n"))
    } else {
        0
    }
}

#[allow(clippy::too_many_arguments)]
fn append_prose_block(
    acc: &mut ChunkAccumulator,
    chunks: &mut Vec<RagChunk>,
    text: &str,
    span: SourceSpan,
    breadcrumb: &[String],
    breadcrumb_path: &str,
    is_heading: bool,
    max_tokens: usize,
    opts: &ChunkOptions,
    doc_title: Option<&str>,
) {
    let overhead = breadcrumb_overhead_tokens(breadcrumb_path, opts.inject_breadcrumbs);
    let content_budget = max_tokens.saturating_sub(overhead).max(16);
    let block_tokens = estimate_tokens(text);

    // If the whole paragraph fits inside a single chunk:
    if block_tokens <= content_budget {
        if !acc.is_empty() {
            let projected = acc.token_count(opts.inject_breadcrumbs) + block_tokens;
            if projected > max_tokens {
                let overlap = if is_heading {
                    Vec::new()
                } else {
                    let max_ov =
                        (content_budget.saturating_sub(block_tokens)).min(content_budget / 2);
                    acc.trailing_overlap_pieces(opts.overlap_sentences, max_ov)
                };
                flush_accumulator(acc, chunks, opts, doc_title);
                acc.breadcrumb = breadcrumb.to_vec();
                acc.breadcrumb_path = breadcrumb_path.to_string();
                if !overlap.is_empty() {
                    acc.pieces.extend(overlap);
                    acc.has_overlap = true;
                }
            }
        } else {
            acc.breadcrumb = breadcrumb.to_vec();
            acc.breadcrumb_path = breadcrumb_path.to_string();
        }

        acc.pieces.push(Piece {
            text: text.to_string(),
            span,
            is_table: false,
            is_equation: false,
            is_heading,
        });
        return;
    }

    // Long paragraph exceeding `content_budget`: split cleanly on sentence boundaries.
    let sentences = split_sentences_with_offsets(text);
    for (sent, rel_lo, rel_hi) in sentences {
        let sent_span = SourceSpan::new(
            span.section_idx,
            span.para_idx,
            span.char_start + rel_lo,
            span.char_start + rel_hi,
        );
        let sent_tokens = estimate_tokens(&sent);

        if sent_tokens <= content_budget {
            if !acc.is_empty()
                && acc.token_count(opts.inject_breadcrumbs) + sent_tokens > max_tokens
            {
                let max_ov = (content_budget.saturating_sub(sent_tokens)).min(content_budget / 2);
                let overlap = acc.trailing_overlap_pieces(opts.overlap_sentences, max_ov);
                flush_accumulator(acc, chunks, opts, doc_title);
                acc.breadcrumb = breadcrumb.to_vec();
                acc.breadcrumb_path = breadcrumb_path.to_string();
                if !overlap.is_empty() {
                    acc.pieces.extend(overlap);
                    acc.has_overlap = true;
                }
            } else if acc.is_empty() {
                acc.breadcrumb = breadcrumb.to_vec();
                acc.breadcrumb_path = breadcrumb_path.to_string();
            }

            acc.pieces.push(Piece {
                text: sent,
                span: sent_span,
                is_table: false,
                is_equation: false,
                is_heading: false,
            });
        } else {
            // Extreme single sentence exceeding `content_budget`: split by token-safe word/char spans
            // without ever breaking inside `$$ ... $$`.
            if !acc.is_empty() {
                flush_accumulator(acc, chunks, opts, doc_title);
            }
            for (sub, sub_lo, sub_hi) in split_oversized_sentence(&sent, content_budget) {
                acc.breadcrumb = breadcrumb.to_vec();
                acc.breadcrumb_path = breadcrumb_path.to_string();
                acc.pieces.push(Piece {
                    text: sub,
                    span: SourceSpan::new(
                        sent_span.section_idx,
                        sent_span.para_idx,
                        sent_span.char_start + sub_lo,
                        sent_span.char_start + sub_hi,
                    ),
                    is_table: false,
                    is_equation: false,
                    is_heading: false,
                });
                flush_accumulator(acc, chunks, opts, doc_title);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_atomic_equation(
    acc: &mut ChunkAccumulator,
    chunks: &mut Vec<RagChunk>,
    eq_text: String,
    span: SourceSpan,
    breadcrumb: &[String],
    breadcrumb_path: &str,
    max_tokens: usize,
    opts: &ChunkOptions,
    doc_title: Option<&str>,
) {
    let eq_tokens = estimate_tokens(&eq_text);
    if !acc.is_empty() && acc.token_count(opts.inject_breadcrumbs) + eq_tokens > max_tokens {
        flush_accumulator(acc, chunks, opts, doc_title);
    }
    if acc.is_empty() {
        acc.breadcrumb = breadcrumb.to_vec();
        acc.breadcrumb_path = breadcrumb_path.to_string();
    }
    acc.pieces.push(Piece {
        text: eq_text,
        span,
        is_table: false,
        is_equation: true,
        is_heading: false,
    });
}

#[allow(clippy::too_many_arguments)]
fn append_table_block(
    acc: &mut ChunkAccumulator,
    chunks: &mut Vec<RagChunk>,
    tbl: &Table,
    span: SourceSpan,
    breadcrumb: &[String],
    breadcrumb_path: &str,
    max_tokens: usize,
    opts: &ChunkOptions,
    doc_title: Option<&str>,
) {
    let resolved = ResolvedTableGrid::from_table(tbl, &opts.table_options);
    let full_text = linearize_resolved(&resolved, opts.table_format, &opts.table_options);
    if full_text.trim().is_empty() {
        return;
    }

    let overhead = breadcrumb_overhead_tokens(breadcrumb_path, opts.inject_breadcrumbs);
    let content_budget = max_tokens.saturating_sub(overhead).max(16);
    let full_tokens = estimate_tokens(&full_text);

    // Atomic table: fits within budget (or has <= 1 data row) -> NEVER split mid-table.
    if full_tokens <= content_budget || resolved.body_row_count() <= 1 {
        if !acc.is_empty() && acc.token_count(opts.inject_breadcrumbs) + full_tokens > max_tokens {
            flush_accumulator(acc, chunks, opts, doc_title);
        }
        if acc.is_empty() {
            acc.breadcrumb = breadcrumb.to_vec();
            acc.breadcrumb_path = breadcrumb_path.to_string();
        }
        acc.pieces.push(Piece {
            text: full_text,
            span,
            is_table: true,
            is_equation: false,
            is_heading: false,
        });
        return;
    }

    // Mega-table exceeding `content_budget`: flush preceding prose and split cleanly by row
    // while repeating the header row(s) in every emitted chunk.
    if !acc.is_empty() {
        flush_accumulator(acc, chunks, opts, doc_title);
    }

    let total_body = resolved.body_row_count();
    let mut part_texts: Vec<String> = Vec::new();
    let mut cursor = 0usize;

    while cursor < total_body {
        // Binary search the maximal `end` in `(cursor + 1)..=total_body` whose linearized
        // sub-table (with repeated headers) stays within `content_budget`.
        let mut lo = cursor + 1;
        let mut hi = total_body;
        let mut best_end = cursor + 1;

        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let candidate_str = render_table_slice(&resolved, tbl, cursor, mid, opts);
            if estimate_tokens(&candidate_str) <= content_budget {
                best_end = mid;
                lo = mid + 1;
            } else if mid == cursor + 1 {
                // Single row + header exceeds budget: still keep the row atomic (never split mid-row).
                best_end = mid;
                break;
            } else {
                hi = mid - 1;
            }
        }

        let part_str = render_table_slice(&resolved, tbl, cursor, best_end, opts);
        part_texts.push(part_str);
        cursor = best_end;
    }

    let total_parts = part_texts.len();
    let repeated = resolved.header_row_count > 0 && opts.repeat_table_headers;

    for (part_index, raw_text) in part_texts.into_iter().enumerate() {
        let text = if opts.inject_breadcrumbs && !breadcrumb_path.is_empty() {
            format!("[{breadcrumb_path}]\n{raw_text}")
        } else {
            raw_text.clone()
        };
        let chunk_index = chunks.len();
        let kind = ChunkKind::TablePart {
            part_index,
            total_parts,
        };
        let spans = vec![span];
        let id = compute_chunk_id(chunk_index, breadcrumb_path, kind, &spans, &text);
        let token_estimate = estimate_tokens(&text);

        let mut metadata = BTreeMap::new();
        if let Some(title) = doc_title {
            metadata.insert("documentTitle".to_string(), title.to_string());
        }
        metadata.insert("tableId".to_string(), tbl.id.to_string());
        metadata.insert(
            "tableFormat".to_string(),
            format!("{:?}", opts.table_format),
        );
        metadata.insert(
            "tablePart".to_string(),
            format!("{}/{}", part_index + 1, total_parts),
        );

        chunks.push(RagChunk {
            id,
            chunk_index,
            kind,
            breadcrumb: breadcrumb.to_vec(),
            breadcrumb_path: breadcrumb_path.to_string(),
            text,
            raw_text,
            token_estimate,
            section_idx: span.section_idx,
            para_start: span.para_idx,
            para_end: span.para_idx,
            spans,
            has_overlap: false,
            table_header_repeated: repeated,
            metadata,
        });
    }
}

fn render_table_slice(
    resolved: &ResolvedTableGrid,
    source: &Table,
    body_start: usize,
    body_end: usize,
    opts: &ChunkOptions,
) -> String {
    if opts.repeat_table_headers {
        let sub = resolved.slice_subtable(source, body_start, body_end);
        linearize_table_with_options(&sub, opts.table_format, &opts.table_options)
    } else {
        // Without header repetition, build a headerless slice.
        let mut sub = resolved.slice_subtable(source, body_start, body_end);
        if resolved.header_row_count > 0 && sub.rows.len() > resolved.header_row_count {
            sub.rows.drain(0..resolved.header_row_count);
            sub.row_count = sub.rows.len() as u16;
            for (r_idx, row) in sub.rows.iter_mut().enumerate() {
                for cell in &mut row.cells {
                    cell.row = r_idx as u16;
                    cell.is_header = false;
                }
            }
        }
        let mut no_infer = opts.table_options.clone();
        no_infer.infer_first_row_header = false;
        linearize_table_with_options(&sub, opts.table_format, &no_infer)
    }
}

fn flush_accumulator(
    acc: &mut ChunkAccumulator,
    chunks: &mut Vec<RagChunk>,
    opts: &ChunkOptions,
    doc_title: Option<&str>,
) {
    if acc.is_empty() {
        return;
    }

    let raw_text = acc.raw_text();
    let text = acc.rendered_text(opts.inject_breadcrumbs);
    let token_estimate = estimate_tokens(&text);

    let has_table = acc.pieces.iter().any(|p| p.is_table);
    let has_eq = acc.pieces.iter().any(|p| p.is_equation);
    let has_prose = acc.pieces.iter().any(|p| !p.is_table && !p.is_equation);

    let kind = match (has_prose, has_table, has_eq) {
        (false, true, false) => ChunkKind::Table,
        (false, false, true) => ChunkKind::Equation,
        (true, false, false) => ChunkKind::Prose,
        _ => ChunkKind::Mixed,
    };

    let spans = coalesce_source_spans(acc.pieces.iter().map(|p| p.span).collect());
    let section_idx = spans.first().map(|s| s.section_idx).unwrap_or(0);
    let para_start = spans.first().map(|s| s.para_idx).unwrap_or(0);
    let para_end = spans.last().map(|s| s.para_idx).unwrap_or(para_start);

    let chunk_index = chunks.len();
    let id = compute_chunk_id(chunk_index, &acc.breadcrumb_path, kind, &spans, &text);

    let mut metadata = BTreeMap::new();
    if let Some(title) = doc_title {
        metadata.insert("documentTitle".to_string(), title.to_string());
    }
    if has_table {
        metadata.insert(
            "tableFormat".to_string(),
            format!("{:?}", opts.table_format),
        );
    }

    chunks.push(RagChunk {
        id,
        chunk_index,
        kind,
        breadcrumb: std::mem::take(&mut acc.breadcrumb),
        breadcrumb_path: std::mem::take(&mut acc.breadcrumb_path),
        text,
        raw_text,
        token_estimate,
        section_idx,
        para_start,
        para_end,
        spans,
        has_overlap: acc.has_overlap,
        table_header_repeated: false,
        metadata,
    });

    acc.pieces.clear();
    acc.has_overlap = false;
}

fn coalesce_source_spans(spans: Vec<SourceSpan>) -> Vec<SourceSpan> {
    let mut out: Vec<SourceSpan> = Vec::with_capacity(spans.len());
    for sp in spans {
        if let Some(last) = out.last_mut()
            && last.section_idx == sp.section_idx
            && last.para_idx == sp.para_idx
            && sp.char_start <= last.char_end + 2
        {
            last.char_start = last.char_start.min(sp.char_start);
            last.char_end = last.char_end.max(sp.char_end);
            continue;
        }
        out.push(sp);
    }
    out
}

fn compute_chunk_id(
    chunk_index: usize,
    breadcrumb_path: &str,
    kind: ChunkKind,
    spans: &[SourceSpan],
    text: &str,
) -> ChunkId {
    let mut buf = Vec::with_capacity(text.len() + breadcrumb_path.len() + 64);
    buf.extend_from_slice(b"hwp2x:rag:chunk:v1\0");
    buf.extend_from_slice(&(chunk_index as u64).to_le_bytes());
    buf.extend_from_slice(&(breadcrumb_path.len() as u64).to_le_bytes());
    buf.extend_from_slice(breadcrumb_path.as_bytes());
    let kind_tag: u8 = match kind {
        ChunkKind::Prose => 1,
        ChunkKind::Table => 2,
        ChunkKind::TablePart { .. } => 3,
        ChunkKind::Equation => 4,
        ChunkKind::Mixed => 5,
    };
    buf.push(kind_tag);
    if let ChunkKind::TablePart {
        part_index,
        total_parts,
    } = kind
    {
        buf.extend_from_slice(&(part_index as u64).to_le_bytes());
        buf.extend_from_slice(&(total_parts as u64).to_le_bytes());
    }
    buf.extend_from_slice(&(spans.len() as u64).to_le_bytes());
    for sp in spans {
        buf.extend_from_slice(&(sp.section_idx as u64).to_le_bytes());
        buf.extend_from_slice(&(sp.para_idx as u64).to_le_bytes());
        buf.extend_from_slice(&(sp.char_start as u64).to_le_bytes());
        buf.extend_from_slice(&(sp.char_end as u64).to_le_bytes());
    }
    buf.extend_from_slice(&(text.len() as u64).to_le_bytes());
    buf.extend_from_slice(text.as_bytes());

    let digest = sha256(&buf);
    ChunkId(sha256_hex(&digest))
}

fn extract_equations(para: &Paragraph) -> Vec<String> {
    para.runs
        .iter()
        .filter_map(|r| match &r.control {
            Some(InlineControl::Equation(eq)) if !eq.script.trim().is_empty() => {
                Some(eq.script.clone())
            }
            _ => None,
        })
        .collect()
}

fn extract_non_object_text(para: &Paragraph) -> String {
    let mut out = String::new();
    for run in &para.runs {
        if !run.text.is_empty() {
            out.push_str(&run.text);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) => {
                    if !f.text.is_empty() {
                        out.push_str(&f.text);
                    } else if !f.instruction.is_empty() {
                        out.push_str(&f.instruction);
                    }
                }
                InlineControl::Tab => out.push(' '),
                InlineControl::LineBreak => out.push('\n'),
                _ => {}
            }
        }
    }
    out.trim().to_string()
}

fn format_prose_paragraph(para: &Paragraph) -> String {
    let mut out = String::new();
    for run in &para.runs {
        if !run.text.is_empty() {
            out.push_str(&run.text);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) => {
                    if !f.text.is_empty() {
                        out.push_str(&f.text);
                    } else if !f.instruction.is_empty() {
                        out.push_str(&f.instruction);
                    }
                }
                InlineControl::Equation(eq) => {
                    let s = eq.script.trim();
                    if !s.is_empty() {
                        if !out.is_empty() && !out.ends_with(' ') {
                            out.push(' ');
                        }
                        out.push_str("$$ ");
                        out.push_str(s);
                        out.push_str(" $$");
                    }
                }
                InlineControl::TextBox(tb) => {
                    for p in &tb.paragraphs {
                        let pt = p.plain_text();
                        if !pt.trim().is_empty() {
                            if !out.is_empty() {
                                out.push(' ');
                            }
                            out.push_str(pt.trim());
                        }
                    }
                }
                InlineControl::Shape(sh) => {
                    for p in &sh.paragraphs {
                        let pt = p.plain_text();
                        if !pt.trim().is_empty() {
                            if !out.is_empty() {
                                out.push(' ');
                            }
                            out.push_str(pt.trim());
                        }
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    out.push_str(&format!("[{}]", fn_obj.number));
                }
                InlineControl::Tab => out.push(' '),
                InlineControl::LineBreak => out.push('\n'),
                _ => {}
            }
        }
    }
    out.trim().to_string()
}

/// Splits an oversized single sentence into token-budgeted segments on whitespace boundaries
/// (or character boundaries for unspaced CJK) while keeping any `$$ ... $$` inline equation atomic.
fn split_oversized_sentence(sent: &str, max_tokens: usize) -> Vec<(String, usize, usize)> {
    let chars: Vec<char> = sent.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }

    // Tokenize into atomic words/equations with char offsets.
    let mut atoms: Vec<(String, usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        if i + 1 < chars.len() && chars[i] == '$' && chars[i + 1] == '$' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '$' && chars[i + 1] == '$') {
                i += 1;
            }
            if i + 1 < chars.len() {
                i += 2;
            } else {
                i = chars.len();
            }
        } else {
            while i < chars.len() && !chars[i].is_whitespace() {
                if i + 1 < chars.len() && chars[i] == '$' && chars[i + 1] == '$' {
                    break;
                }
                i += 1;
            }
        }
        let s: String = chars[start..i].iter().collect();
        atoms.push((s, start, i));
    }

    let mut out: Vec<(String, usize, usize)> = Vec::new();
    let mut cur_text = String::new();
    let mut cur_lo = 0usize;
    let mut cur_hi = 0usize;

    for (atom, a_lo, a_hi) in atoms {
        if cur_text.is_empty() {
            // If a single non-equation unspaced CJK atom still exceeds `max_tokens`, slice by chars.
            if !atom.starts_with("$$") && estimate_tokens(&atom) > max_tokens {
                let a_chars: Vec<char> = atom.chars().collect();
                let mut pos = 0usize;
                while pos < a_chars.len() {
                    let mut end = (pos + max_tokens).min(a_chars.len());
                    while end > pos + 1
                        && estimate_tokens(&a_chars[pos..end].iter().collect::<String>())
                            > max_tokens
                    {
                        end -= 1;
                    }
                    let piece: String = a_chars[pos..end].iter().collect();
                    out.push((piece, a_lo + pos, a_lo + end));
                    pos = end;
                }
            } else {
                cur_text = atom;
                cur_lo = a_lo;
                cur_hi = a_hi;
            }
            continue;
        }

        let candidate = format!("{cur_text} {atom}");
        if estimate_tokens(&candidate) <= max_tokens {
            cur_text = candidate;
            cur_hi = a_hi;
        } else {
            out.push((std::mem::take(&mut cur_text), cur_lo, cur_hi));
            cur_text = atom;
            cur_lo = a_lo;
            cur_hi = a_hi;
        }
    }

    if !cur_text.is_empty() {
        out.push((cur_text, cur_lo, cur_hi));
    }

    out
}

/// Serializes a slice of [`RagChunk`]s as newline-delimited JSON (JSONL).
pub fn chunks_to_jsonl(chunks: &[RagChunk]) -> String {
    let mut out = String::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if let Ok(line) = serde_json::to_string(chunk) {
            out.push_str(&line);
        }
    }
    out
}

/// Chunks `doc` with `opts` and directly exports the result as JSONL.
pub fn chunk_document_to_jsonl(doc: &Document, opts: &ChunkOptions) -> String {
    let chunks = chunk_document(doc, opts);
    chunks_to_jsonl(&chunks)
}
