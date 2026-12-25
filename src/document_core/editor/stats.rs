//! Live Table of Contents (TOC) with Resolved Page Numbers & Real-Time Korean Manuscript Statistics.
//!
//! Computes Hangul syllables, Hanja, Latin words, Korean eojeol (`어절`), UTF-16 code units,
//! structural counts, and 200-character manuscript sheet equivalents (`200자 원고지 매수`).

use crate::document_core::DocumentCore;
use crate::document_core::editor::cursor::NodePath;
use crate::model::{Document, HeadingKind, InlineControl, Paragraph};
use crate::paint::PaintOp;
use crate::renderer::pagination::LayoutPage;
use serde::{Deserialize, Serialize};

/// Single entry in the live Table of Contents (`query_live_toc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TocEntry {
    /// 0-based outline/heading level (`0..=8`, where `0` = Heading 1 / 개요 1).
    pub level: u8,
    /// Rendered hierarchical outline prefix (e.g., `"1."`, `"1.2."`, `"1.2.1."`).
    pub prefix: String,
    /// Trimmed heading text.
    pub title: String,
    /// Resolved 1-based page number from [`crate::document_core::LayoutCache`].
    pub page_number: usize,
    /// Universal anchor path for jumping the editor caret directly to this heading.
    pub path: NodePath,
}

/// Real-time document and Korean publishing/manuscript statistics (`query_document_stats`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentStats {
    pub page_count: usize,
    pub section_count: usize,
    pub paragraph_count: usize,
    pub non_empty_paragraph_count: usize,
    pub table_count: usize,
    pub table_cell_count: usize,
    pub picture_count: usize,
    pub equation_count: usize,
    pub footnote_count: usize,
    pub endnote_count: usize,
    /// Total Unicode characters including whitespace (`글자 수 (공백 포함)`).
    pub char_count_with_spaces: usize,
    /// Total Unicode characters excluding whitespace (`글자 수 (공백 제외)`).
    pub char_count_no_spaces: usize,
    /// Modern Hangul syllables (`U+AC00..=U+D7A3`).
    pub hangul_syllable_count: usize,
    /// CJK Unified / Compatibility Ideographs (`한자`).
    pub hanja_count: usize,
    /// Whitespace-delimited tokens containing Latin letters/digits.
    pub latin_word_count: usize,
    /// Korean whitespace-delimited words (`어절`, matching Hancom Office 문서 통계).
    pub eojeol_count: usize,
    /// Alias matching standard word count (`word_count == eojeol_count`).
    pub word_count: usize,
    /// Total UTF-16 code units across all text runs (JS/WASM DOM length).
    pub utf16_code_unit_count: usize,
    /// Total visual lines counted from paginated layout (or non-empty paragraphs fallback).
    pub line_count: usize,
    /// Korean 200-character manuscript sheets (`200자 원고지 매수 = ceil(char_count_with_spaces / 200)`).
    pub manuscript_200_pages: usize,
    /// Exact fractional 200-character manuscript sheet count (`char_count_with_spaces / 200.0`).
    pub manuscript_200_pages_exact: f64,
}

/// Extract live Table of Contents entries with 1-based resolved page numbers from `core`.
pub fn query_live_toc(core: &DocumentCore) -> Vec<TocEntry> {
    let doc = core.document();
    let pages = core.layout_pages_shared();
    let ts_table = core.text_source_table();

    let mut entries = Vec::new();
    let mut counters = [0u32; 9];

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let Some(level) = detect_heading_level(doc, para) else {
                continue;
            };
            let title = para.plain_text().trim().to_string();
            if title.is_empty() {
                continue;
            }
            let lvl = usize::from(level.min(8));
            counters[lvl] += 1;
            for c in &mut counters[(lvl + 1)..] {
                *c = 0;
            }

            let prefix = (0..=lvl)
                .map(|i| counters[i].max(1).to_string())
                .collect::<Vec<_>>()
                .join(".");

            // Resolve 1-based page number from TextSourceTable first, falling back to LayoutPages scan.
            let page_idx_0 = ts_table
                .entries()
                .iter()
                .find(|e| e.logical_start.section_idx == s_idx && e.logical_start.para_idx == p_idx)
                .map(|e| e.page_idx)
                .or_else(|| find_page_by_text(&pages, &title))
                .unwrap_or(0);

            entries.push(TocEntry {
                level: lvl as u8,
                prefix,
                title,
                page_number: page_idx_0 + 1,
                path: NodePath::body(s_idx, p_idx),
            });
        }
    }

    entries
}

/// Detect whether `para` is a TOC-eligible heading paragraph and return its 0-based level (`0..=8`).
pub fn detect_heading_level(doc: &Document, para: &Paragraph) -> Option<u8> {
    let ps = doc.doc_info.para_shape(para.para_shape_id);
    if ps.heading_kind == HeadingKind::Outline {
        return Some(ps.heading_level.min(8));
    }
    if let Some(style) = doc.doc_info.styles.iter().find(|s| s.id == para.style_id)
        && let Some(lvl) = parse_heading_style_level(&style.name)
            .or_else(|| parse_heading_style_level(&style.english_name))
    {
        return Some(lvl);
    }
    None
}

fn parse_heading_style_level(name: &str) -> Option<u8> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["heading", "outline", "title"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits = rest.trim();
            if digits.is_empty() {
                return Some(0);
            }
            if let Ok(n) = digits.parse::<u8>()
                && (1..=9).contains(&n)
            {
                return Some(n - 1);
            }
        }
    }
    for prefix in ["개요", "제목"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let digits = rest.trim();
            if digits.is_empty() {
                return Some(0);
            }
            if let Ok(n) = digits.parse::<u8>()
                && (1..=9).contains(&n)
            {
                return Some(n - 1);
            }
        }
    }
    None
}

fn find_page_by_text(pages: &[LayoutPage], needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    for page in pages {
        for (_, op) in &page.paint_ops {
            if let PaintOp::TextRun { text, .. } = op
                && (text.contains(needle) || needle.contains(text.trim()) && text.trim().len() >= 2)
            {
                return Some(page.page_index);
            }
        }
    }
    None
}

/// Compute comprehensive Korean publishing & structural statistics for `core` using cached layout.
pub fn query_document_stats(core: &DocumentCore) -> DocumentStats {
    let pages = core.layout_pages_shared();
    compute_document_stats(core.document(), &pages)
}

/// Compute [`DocumentStats`] directly from a [`Document`] and its paginated [`LayoutPage`] slice.
pub fn compute_document_stats(doc: &Document, pages: &[LayoutPage]) -> DocumentStats {
    let mut stats = DocumentStats {
        page_count: pages.len(),
        section_count: doc.sections.len(),
        ..DocumentStats::default()
    };

    for sec in &doc.sections {
        for p in &sec.paragraphs {
            accumulate_paragraph_stats(p, &mut stats);
        }
    }

    // Count visual lines from paginated TextRuns grouped by distinct `(page_idx, quantized_baseline_y)`
    let mut line_count = 0usize;
    for page in pages {
        let mut last_y: Option<i64> = None;
        for (_, op) in &page.paint_ops {
            if let PaintOp::TextRun { y, text, .. } = op
                && !text.is_empty()
            {
                let qy = (*y * 2.0).round() as i64;
                if last_y != Some(qy) {
                    line_count += 1;
                    last_y = Some(qy);
                }
            }
        }
    }
    stats.line_count = line_count.max(stats.non_empty_paragraph_count);
    stats.word_count = stats.eojeol_count;
    stats.manuscript_200_pages = if stats.char_count_with_spaces == 0 {
        0
    } else {
        stats.char_count_with_spaces.div_ceil(200)
    };
    stats.manuscript_200_pages_exact = stats.char_count_with_spaces as f64 / 200.0;

    stats
}

fn accumulate_paragraph_stats(para: &Paragraph, stats: &mut DocumentStats) {
    stats.paragraph_count += 1;

    // Collect direct inline text of this paragraph without double-counting nested sub-containers
    let mut direct_text = String::new();
    for run in &para.runs {
        if !run.text.is_empty() {
            direct_text.push_str(&run.text);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    stats.table_count += 1;
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            stats.table_cell_count += 1;
                            for cp in &cell.paragraphs {
                                accumulate_paragraph_stats(cp, stats);
                            }
                        }
                    }
                }
                InlineControl::Picture(_) | InlineControl::Emf(_) => {
                    stats.picture_count += 1;
                }
                InlineControl::Equation(_) => {
                    stats.equation_count += 1;
                }
                InlineControl::Footnote(fn_obj) => {
                    if fn_obj.is_endnote {
                        stats.endnote_count += 1;
                    } else {
                        stats.footnote_count += 1;
                    }
                    for cp in &fn_obj.paragraphs {
                        accumulate_paragraph_stats(cp, stats);
                    }
                }
                InlineControl::TextBox(tb) => {
                    for cp in &tb.paragraphs {
                        accumulate_paragraph_stats(cp, stats);
                    }
                }
                InlineControl::Shape(sh) => {
                    for cp in &sh.paragraphs {
                        accumulate_paragraph_stats(cp, stats);
                    }
                }
                InlineControl::Field(f) => {
                    if !f.text.is_empty() {
                        direct_text.push_str(&f.text);
                    }
                }
                InlineControl::Tab => direct_text.push('\t'),
                InlineControl::LineBreak => direct_text.push('\n'),
                _ => {}
            }
        }
    }

    if !direct_text.trim().is_empty() {
        stats.non_empty_paragraph_count += 1;
    }

    accumulate_text_metrics(&direct_text, stats);
}

fn accumulate_text_metrics(text: &str, stats: &mut DocumentStats) {
    if text.is_empty() {
        return;
    }
    for ch in text.chars() {
        stats.char_count_with_spaces += 1;
        stats.utf16_code_unit_count += ch.len_utf16();
        if !ch.is_whitespace() {
            stats.char_count_no_spaces += 1;
        }
        let cp = ch as u32;
        if (0xAC00..=0xD7A3).contains(&cp) {
            stats.hangul_syllable_count += 1;
        } else if (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
        {
            stats.hanja_count += 1;
        }
    }

    for token in text.split_whitespace() {
        if !token.is_empty() {
            stats.eojeol_count += 1;
            if token.chars().any(|c| c.is_ascii_alphanumeric()) {
                stats.latin_word_count += 1;
            }
        }
    }
}
