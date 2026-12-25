//! Semantic Hierarchical Document Outline Tree (`DocumentOutlineTree`).
//!
//! Extracts a multi-level heading hierarchy and stable breadcrumb paths from a
//! [`Document`] by combining four complementary signals:
//! 1. Explicit [`crate::model::StyleDef`] names (`개요 1..6`, `제목 1..6`, `표제`, `Outline 1..6`, `Heading 1..6`, `Title`).
//! 2. Explicit [`crate::model::ParaShape`] outline metadata (`heading_kind == HeadingKind::Outline` & `heading_level`).
//! 3. Korean public-document & statutory/contract numbering (`제1편`, `제1장`, `제1절`, `제1관`,
//!    `제1조`, `제1조의2`, `Ⅰ.`, `1.`, `1.1`, `가.`, `1)`, `가)`, `(1)`, `(가)`, `①`).
//! 4. Typography / font-size prominence relative to the document's modal body font size.
//!
//! 100% WASM-safe and deterministic.

use crate::model::{Document, HeadingKind, InlineControl, Paragraph};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Signal that identified a paragraph as a semantic heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HeadingSource {
    /// Detected from `DocInfo::styles` (`StyleDef::name` / `english_name`).
    StyleDef,
    /// Detected from `ParaShape::heading_kind == Outline` and `heading_level`.
    ParaShapeOutline,
    /// Detected from Korean public-document or statutory numbering prefixes.
    KoreanNumbering,
    /// Detected from visual font-size / bold prominence relative to body text.
    FontProminence,
}

/// Configuration knobs for [`build_outline_tree_with_options`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineOptions {
    /// Separator used when formatting breadcrumb paths (default `" > "`).
    pub breadcrumb_separator: String,
    /// Detect headings via `StyleDef` naming conventions.
    pub detect_style_headings: bool,
    /// Detect headings via `ParaShape.heading_kind` / `heading_level`.
    pub detect_para_shape_headings: bool,
    /// Detect headings via Korean public-doc / legal numbering (`1.`, `가.`, `제1조`, ...).
    pub detect_korean_numbering: bool,
    /// Detect headings via font-size prominence relative to document body text.
    pub detect_font_prominence: bool,
    /// Minimum ratio `para_font_pt / body_font_pt` for font-prominence heading promotion.
    pub prominence_ratio: f64,
    /// Maximum character length for heuristic (numbering / font-prominence) headings.
    pub max_heuristic_heading_chars: usize,
}

impl Default for OutlineOptions {
    fn default() -> Self {
        Self {
            breadcrumb_separator: " > ".to_string(),
            detect_style_headings: true,
            detect_para_shape_headings: true,
            detect_korean_numbering: true,
            detect_font_prominence: true,
            prominence_ratio: 1.2,
            max_heuristic_heading_chars: 120,
        }
    }
}

/// A hierarchical node in [`DocumentOutlineTree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineNode {
    /// Deterministic 0-based sequential heading ID in document order.
    pub id: usize,
    /// Stable hierarchical path identifier (e.g. `"0"`, `"0.1"`, `"0.1.0"`).
    pub stable_id: String,
    /// Semantic heading level (`1..=6`).
    pub level: u8,
    /// Trimmed heading title text.
    pub title: String,
    /// Section index where this heading appears.
    pub section_idx: usize,
    /// Paragraph index within `section_idx` where this heading appears.
    pub para_idx: usize,
    /// Inclusive end section index governed by this heading's scope.
    pub end_section_idx: usize,
    /// Inclusive end paragraph index governed by this heading's scope.
    pub end_para_idx: usize,
    /// Detection signal that classified this heading.
    pub source: HeadingSource,
    /// Breadcrumb chain from root heading down to and including this heading.
    pub breadcrumb: Vec<String>,
    /// Joined breadcrumb path string (e.g. `"제2장 계약조건 > 제5조 대금지급"`).
    pub breadcrumb_path: String,
    /// Nested child headings.
    pub children: Vec<OutlineNode>,
}

/// Flat index entry mirroring an [`OutlineNode`] for O(log N) paragraph-to-breadcrumb lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineEntry {
    pub id: usize,
    pub stable_id: String,
    pub level: u8,
    pub title: String,
    pub section_idx: usize,
    pub para_idx: usize,
    pub end_section_idx: usize,
    pub end_para_idx: usize,
    pub source: HeadingSource,
    pub breadcrumb: Vec<String>,
    pub breadcrumb_path: String,
}

/// Complete semantic outline tree extracted from a [`Document`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentOutlineTree {
    /// Optional document title from `DocumentSummary::title`.
    pub document_title: Option<String>,
    /// Estimated modal body font size in typographic points.
    pub body_font_size_pt: f64,
    /// Separator used in `breadcrumb_path`.
    pub breadcrumb_separator: String,
    /// Top-level outline nodes.
    pub roots: Vec<OutlineNode>,
    /// All headings in strictly ascending `(section_idx, para_idx)` document order.
    pub flat_entries: Vec<OutlineEntry>,
}

impl DocumentOutlineTree {
    /// Returns the active [`OutlineEntry`] governing `(section_idx, para_idx)`, if any.
    pub fn entry_for_paragraph(
        &self,
        section_idx: usize,
        para_idx: usize,
    ) -> Option<&OutlineEntry> {
        if self.flat_entries.is_empty() {
            return None;
        }
        let target = (section_idx, para_idx);
        let pos = self
            .flat_entries
            .partition_point(|e| (e.section_idx, e.para_idx) <= target);
        if pos == 0 {
            None
        } else {
            self.flat_entries.get(pos - 1)
        }
    }

    /// Returns the breadcrumb trail (`Vec<String>`) active at `(section_idx, para_idx)`.
    pub fn breadcrumb_for(&self, section_idx: usize, para_idx: usize) -> Vec<String> {
        self.entry_for_paragraph(section_idx, para_idx)
            .map(|e| e.breadcrumb.clone())
            .unwrap_or_default()
    }

    /// Returns the formatted breadcrumb path string active at `(section_idx, para_idx)`
    /// using the tree's configured separator.
    pub fn breadcrumb_path_for(&self, section_idx: usize, para_idx: usize) -> String {
        self.entry_for_paragraph(section_idx, para_idx)
            .map(|e| e.breadcrumb_path.clone())
            .unwrap_or_default()
    }

    /// Returns the formatted breadcrumb path string active at `(section_idx, para_idx)`
    /// using a custom separator.
    pub fn breadcrumb_path_with_sep(
        &self,
        section_idx: usize,
        para_idx: usize,
        sep: &str,
    ) -> String {
        self.entry_for_paragraph(section_idx, para_idx)
            .map(|e| e.breadcrumb.join(sep))
            .unwrap_or_default()
    }

    /// Returns true if `(section_idx, para_idx)` is itself a detected heading paragraph.
    pub fn is_heading(&self, section_idx: usize, para_idx: usize) -> bool {
        let target = (section_idx, para_idx);
        self.flat_entries
            .binary_search_by_key(&target, |e| (e.section_idx, e.para_idx))
            .is_ok()
    }

    /// Total number of headings detected in the document.
    pub fn heading_count(&self) -> usize {
        self.flat_entries.len()
    }

    /// Renders a clean Markdown Table of Contents from the outline tree.
    pub fn to_toc_markdown(&self) -> String {
        let mut out = String::new();
        for entry in &self.flat_entries {
            let indent = "  ".repeat(usize::from(entry.level.saturating_sub(1)));
            out.push_str(&format!("{indent}- {}\n", entry.title));
        }
        out
    }
}

/// Builds a [`DocumentOutlineTree`] using default [`OutlineOptions`].
pub fn build_outline_tree(doc: &Document) -> DocumentOutlineTree {
    build_outline_tree_with_options(doc, &OutlineOptions::default())
}

/// Builds a [`DocumentOutlineTree`] with explicit [`OutlineOptions`].
pub fn build_outline_tree_with_options(
    doc: &Document,
    opts: &OutlineOptions,
) -> DocumentOutlineTree {
    let body_font_size_pt = estimate_body_font_size_pt(doc);

    // Pass 1: Collect raw candidate headings across all sections and paragraphs.
    #[derive(Debug, Clone)]
    struct RawCandidate {
        section_idx: usize,
        para_idx: usize,
        title: String,
        source: HeadingSource,
        explicit_level: Option<u8>,
        korean_kind: Option<KoreanHeadingKind>,
        font_pt_tenths: Option<u32>,
    }

    let mut raw: Vec<RawCandidate> = Vec::new();
    let mut has_part = false;
    let mut has_chapter = false;
    let mut has_section_legal = false;
    let mut has_explicit_h1 = false;
    let mut prominent_sizes_desc: Vec<u32> = Vec::new();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            if is_non_text_object_paragraph(para) {
                continue;
            }
            let text = normalize_heading_text(&para.plain_text());
            if text.is_empty() {
                continue;
            }
            let char_count = text.chars().count();

            // Signal 1: Explicit StyleDef
            if opts.detect_style_headings
                && let Some(lvl) = detect_style_heading_level(doc, para)
            {
                if lvl == 1 {
                    has_explicit_h1 = true;
                }
                if let Some(k) = detect_korean_numbering(&text) {
                    record_korean_presence(
                        k,
                        &mut has_part,
                        &mut has_chapter,
                        &mut has_section_legal,
                    );
                }
                raw.push(RawCandidate {
                    section_idx: s_idx,
                    para_idx: p_idx,
                    title: text,
                    source: HeadingSource::StyleDef,
                    explicit_level: Some(lvl),
                    korean_kind: None,
                    font_pt_tenths: None,
                });
                continue;
            }

            // Signal 2: Explicit ParaShape.heading_kind / heading_level
            if opts.detect_para_shape_headings
                && let Some(lvl) = detect_para_shape_heading_level(doc, para)
            {
                if lvl == 1 {
                    has_explicit_h1 = true;
                }
                if let Some(k) = detect_korean_numbering(&text) {
                    record_korean_presence(
                        k,
                        &mut has_part,
                        &mut has_chapter,
                        &mut has_section_legal,
                    );
                }
                raw.push(RawCandidate {
                    section_idx: s_idx,
                    para_idx: p_idx,
                    title: text,
                    source: HeadingSource::ParaShapeOutline,
                    explicit_level: Some(lvl),
                    korean_kind: None,
                    font_pt_tenths: None,
                });
                continue;
            }

            // Heuristic signals respect maximum heading length.
            if char_count > opts.max_heuristic_heading_chars {
                continue;
            }

            // Signal 3: Korean public-doc & statutory numbering
            if opts.detect_korean_numbering
                && let Some(kind) = detect_korean_numbering(&text)
            {
                record_korean_presence(
                    kind,
                    &mut has_part,
                    &mut has_chapter,
                    &mut has_section_legal,
                );
                raw.push(RawCandidate {
                    section_idx: s_idx,
                    para_idx: p_idx,
                    title: text,
                    source: HeadingSource::KoreanNumbering,
                    explicit_level: None,
                    korean_kind: Some(kind),
                    font_pt_tenths: None,
                });
                continue;
            }

            // Signal 4: Font-size / bold prominence
            if opts.detect_font_prominence {
                let (para_pt, is_bold) = dominant_para_typography(doc, para);
                let ratio_hit = para_pt >= body_font_size_pt * opts.prominence_ratio;
                let bold_hit = is_bold && para_pt >= body_font_size_pt + 1.5;
                if ratio_hit || bold_hit {
                    let tenths = (para_pt * 10.0).round() as u32;
                    if !prominent_sizes_desc.contains(&tenths) {
                        prominent_sizes_desc.push(tenths);
                    }
                    raw.push(RawCandidate {
                        section_idx: s_idx,
                        para_idx: p_idx,
                        title: text,
                        source: HeadingSource::FontProminence,
                        explicit_level: None,
                        korean_kind: None,
                        font_pt_tenths: Some(tenths),
                    });
                }
            }
        }
    }

    prominent_sizes_desc.sort_unstable_by(|a, b| b.cmp(a));

    // Pass 2: Resolve concrete 1..=6 levels for every heading candidate.
    struct ResolvedHeading {
        id: usize,
        level: u8,
        title: String,
        section_idx: usize,
        para_idx: usize,
        source: HeadingSource,
    }

    let mut resolved: Vec<ResolvedHeading> = Vec::with_capacity(raw.len());
    for (id, cand) in raw.into_iter().enumerate() {
        let level = if let Some(lvl) = cand.explicit_level {
            lvl.clamp(1, 6)
        } else if let Some(kind) = cand.korean_kind {
            resolve_korean_level(
                kind,
                has_part,
                has_chapter,
                has_section_legal,
                has_explicit_h1,
            )
        } else if let Some(tenths) = cand.font_pt_tenths {
            let rank = prominent_sizes_desc
                .iter()
                .position(|&s| s == tenths)
                .unwrap_or(0);
            ((rank + 1) as u8).clamp(1, 6)
        } else {
            1
        };
        resolved.push(ResolvedHeading {
            id,
            level,
            title: cand.title,
            section_idx: cand.section_idx,
            para_idx: cand.para_idx,
            source: cand.source,
        });
    }

    // Pass 3: Compute document end coordinates and per-heading scopes.
    let (doc_end_sec, doc_end_para) = last_paragraph_coord(doc);
    let mut scopes: Vec<(usize, usize)> = vec![(doc_end_sec, doc_end_para); resolved.len()];
    for i in 0..resolved.len() {
        let my_lvl = resolved[i].level;
        for next in resolved.iter().skip(i + 1) {
            if next.level <= my_lvl {
                scopes[i] = prev_paragraph_coord(doc, next.section_idx, next.para_idx)
                    .unwrap_or((resolved[i].section_idx, resolved[i].para_idx));
                break;
            }
        }
    }

    // Pass 4: Build hierarchical tree, breadcrumbs, and stable IDs via an active ancestor stack.
    let mut flat_entries: Vec<OutlineEntry> = Vec::with_capacity(resolved.len());
    // Stack holds `(level, title, stable_id, child_counter)` for breadcrumb & stable_id assignment.
    let mut path_stack: Vec<(u8, String, String)> = Vec::new();
    let mut root_counter = 0usize;
    let mut child_counters: BTreeMap<String, usize> = BTreeMap::new();

    for (i, h) in resolved.iter().enumerate() {
        while path_stack.last().is_some_and(|(lvl, _, _)| *lvl >= h.level) {
            path_stack.pop();
        }
        let stable_id = if let Some((_, _, parent_sid)) = path_stack.last() {
            let count = child_counters.entry(parent_sid.clone()).or_insert(0);
            let sid = format!("{parent_sid}.{count}");
            *count += 1;
            sid
        } else {
            let sid = root_counter.to_string();
            root_counter += 1;
            sid
        };
        path_stack.push((h.level, h.title.clone(), stable_id.clone()));

        let breadcrumb: Vec<String> = path_stack.iter().map(|(_, t, _)| t.clone()).collect();
        let breadcrumb_path = breadcrumb.join(&opts.breadcrumb_separator);
        let (end_section_idx, end_para_idx) = scopes[i];

        flat_entries.push(OutlineEntry {
            id: h.id,
            stable_id,
            level: h.level,
            title: h.title.clone(),
            section_idx: h.section_idx,
            para_idx: h.para_idx,
            end_section_idx,
            end_para_idx,
            source: h.source,
            breadcrumb,
            breadcrumb_path,
        });
    }

    let roots = nest_flat_entries(&flat_entries);
    let document_title = {
        let t = doc.summary.title.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    };

    DocumentOutlineTree {
        document_title,
        body_font_size_pt,
        breadcrumb_separator: opts.breadcrumb_separator.clone(),
        roots,
        flat_entries,
    }
}

fn nest_flat_entries(entries: &[OutlineEntry]) -> Vec<OutlineNode> {
    let mut roots: Vec<OutlineNode> = Vec::new();
    let mut stack: Vec<OutlineNode> = Vec::new();

    for entry in entries {
        let node = OutlineNode {
            id: entry.id,
            stable_id: entry.stable_id.clone(),
            level: entry.level,
            title: entry.title.clone(),
            section_idx: entry.section_idx,
            para_idx: entry.para_idx,
            end_section_idx: entry.end_section_idx,
            end_para_idx: entry.end_para_idx,
            source: entry.source,
            breadcrumb: entry.breadcrumb.clone(),
            breadcrumb_path: entry.breadcrumb_path.clone(),
            children: Vec::new(),
        };
        while stack.last().is_some_and(|top| top.level >= node.level) {
            let Some(finished) = stack.pop() else {
                break;
            };
            if let Some(parent) = stack.last_mut() {
                parent.children.push(finished);
            } else {
                roots.push(finished);
            }
        }
        stack.push(node);
    }

    while let Some(finished) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    roots
}

fn is_non_text_object_paragraph(para: &Paragraph) -> bool {
    let has_table_or_eq = para.runs.iter().any(|r| {
        matches!(
            r.control,
            Some(InlineControl::Table(_)) | Some(InlineControl::Equation(_))
        )
    });
    if !has_table_or_eq {
        return false;
    }
    para.runs.iter().all(|r| r.text.trim().is_empty())
}

fn normalize_heading_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn detect_style_heading_level(doc: &Document, para: &Paragraph) -> Option<u8> {
    let style = doc
        .doc_info
        .styles
        .iter()
        .find(|s| s.id == para.style_id)
        .or_else(|| doc.doc_info.styles.get(para.style_id as usize))?;

    parse_style_name_level(&style.name).or_else(|| parse_style_name_level(&style.english_name))
}

fn parse_style_name_level(name: &str) -> Option<u8> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // Exact title / subtitle styles
    if matches!(lower.as_str(), "title" | "document title" | "doc title")
        || matches!(trimmed, "제목" | "표제" | "문서 제목")
    {
        return Some(1);
    }
    if matches!(lower.as_str(), "subtitle" | "sub title") || matches!(trimmed, "부제" | "부제목")
    {
        return Some(2);
    }

    // Numbered prefixes: "Heading 1", "Outline 2", "H3", "개요 1", "제목 2", "장 1"
    for prefix in [
        "heading", "outline", "title", "level", "h", "개요", "제목", "표제", "수준",
    ] {
        let rest = if prefix.is_ascii() {
            lower.strip_prefix(prefix)
        } else {
            trimmed.strip_prefix(prefix)
        };
        if let Some(after) = rest {
            let after_trimmed = after.trim_start_matches([' ', '-', '_', ':']);
            if !after_trimmed.is_empty()
                && after_trimmed.chars().all(|c| c.is_ascii_digit())
                && let Ok(num) = after_trimmed.parse::<u8>()
                && (1..=10).contains(&num)
            {
                return Some(num.clamp(1, 6));
            }
        }
    }

    None
}

fn detect_para_shape_heading_level(doc: &Document, para: &Paragraph) -> Option<u8> {
    let ps = doc.doc_info.para_shape(para.para_shape_id);
    if ps.heading_kind == HeadingKind::Outline {
        return Some((ps.heading_level.saturating_add(1)).clamp(1, 6));
    }
    None
}

fn estimate_body_font_size_pt(doc: &Document) -> f64 {
    // Accumulate character weights per font size (in 0.1pt buckets) across non-explicit-heading paragraphs.
    let mut histogram: BTreeMap<u32, usize> = BTreeMap::new();
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            if is_non_text_object_paragraph(para) {
                continue;
            }
            if detect_style_heading_level(doc, para).is_some()
                || detect_para_shape_heading_level(doc, para).is_some()
            {
                continue;
            }
            for run in &para.runs {
                let len = run.text.trim().chars().count();
                if len == 0 {
                    continue;
                }
                let cs = doc.doc_info.char_shape(run.char_shape_id);
                let pt = cs.base_size.to_pt();
                if pt > 1.0 {
                    let bucket = (pt * 10.0).round() as u32;
                    *histogram.entry(bucket).or_insert(0) += len;
                }
            }
        }
    }

    histogram
        .into_iter()
        .max_by(|(pt_a, cnt_a), (pt_b, cnt_b)| cnt_a.cmp(cnt_b).then_with(|| pt_b.cmp(pt_a)))
        .map(|(bucket, _)| f64::from(bucket) / 10.0)
        .unwrap_or(10.0)
}

fn dominant_para_typography(doc: &Document, para: &Paragraph) -> (f64, bool) {
    let mut total_chars = 0usize;
    let mut bold_chars = 0usize;
    let mut weighted_pt = 0.0f64;

    for run in &para.runs {
        let len = run.text.trim().chars().count();
        if len == 0 {
            continue;
        }
        let cs = doc.doc_info.char_shape(run.char_shape_id);
        let pt = cs.base_size.to_pt();
        if pt > 1.0 {
            total_chars += len;
            weighted_pt += pt * (len as f64);
            if cs.bold {
                bold_chars += len;
            }
        }
    }

    if total_chars == 0 {
        (10.0, false)
    } else {
        (
            weighted_pt / (total_chars as f64),
            bold_chars * 2 >= total_chars,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KoreanHeadingKind {
    Part,             // 제1편
    Chapter,          // 제1장
    SectionLegal,     // 제1절
    Subsection,       // 제1관
    Article,          // 제1조, 제1조의2
    RomanDot,         // Ⅰ., Ⅱ., I., II.
    DecimalMulti(u8), // 1.1, 1.1.1
    ArabicDot,        // 1.
    HangulDot,        // 가.
    ArabicParen,      // 1)
    HangulParen,      // 가)
    ParenArabic,      // (1)
    ParenHangul,      // (가)
    CircledNumber,    // ①..⑮
}

fn record_korean_presence(
    kind: KoreanHeadingKind,
    has_part: &mut bool,
    has_chapter: &mut bool,
    has_section_legal: &mut bool,
) {
    match kind {
        KoreanHeadingKind::Part => *has_part = true,
        KoreanHeadingKind::Chapter => *has_chapter = true,
        KoreanHeadingKind::SectionLegal => *has_section_legal = true,
        _ => {}
    }
}

fn resolve_korean_level(
    kind: KoreanHeadingKind,
    has_part: bool,
    has_chapter: bool,
    has_section_legal: bool,
    has_explicit_h1: bool,
) -> u8 {
    match kind {
        KoreanHeadingKind::Part => 1,
        KoreanHeadingKind::Chapter => {
            if has_part {
                2
            } else {
                1
            }
        }
        KoreanHeadingKind::SectionLegal => {
            if has_part {
                3
            } else {
                2
            }
        }
        KoreanHeadingKind::Subsection => {
            if has_part {
                4
            } else {
                3
            }
        }
        KoreanHeadingKind::Article => {
            let mut lvl = 1u8;
            if has_part {
                lvl += 1;
            }
            if has_chapter || has_explicit_h1 {
                lvl += 1;
            }
            if has_section_legal {
                lvl += 1;
            }
            lvl.clamp(1, 6)
        }
        KoreanHeadingKind::RomanDot => 1,
        KoreanHeadingKind::DecimalMulti(depth) => depth.clamp(1, 6),
        KoreanHeadingKind::ArabicDot => {
            if has_chapter {
                2
            } else {
                1
            }
        }
        KoreanHeadingKind::HangulDot => {
            if has_chapter {
                3
            } else {
                2
            }
        }
        KoreanHeadingKind::ArabicParen => {
            if has_chapter {
                4
            } else {
                3
            }
        }
        KoreanHeadingKind::HangulParen => {
            if has_chapter {
                5
            } else {
                4
            }
        }
        KoreanHeadingKind::ParenArabic => 5,
        KoreanHeadingKind::ParenHangul => 6,
        KoreanHeadingKind::CircledNumber => 6,
    }
}

/// Korean public-document syllable sequence: 가, 나, 다, 라, 마, 바, 사, 아, 자, 차, 카, 타, 파, 하.
fn is_korean_list_syllable(ch: char) -> bool {
    matches!(
        ch,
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
}

fn is_circled_number(ch: char) -> bool {
    let cp = ch as u32;
    (0x2460..=0x2473).contains(&cp) // ①..⑳
}

/// Detects Korean legal / statutory and public-document numbering prefixes.
fn detect_korean_numbering(text: &str) -> Option<KoreanHeadingKind> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }

    // 1. Korean statutory / contract headings: 제1편, 제2장, 제3절, 제1관, 제5조, 제5조의2
    if let Some(rest) = s.strip_prefix('제') {
        let rest_trimmed = rest.trim_start();
        let digits_len = rest_trimmed
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len > 0 && digits_len <= 4 {
            let after_num = rest_trimmed[digits_len..].trim_start();
            let mut chars = after_num.chars();
            if let Some(unit) = chars.next() {
                let tail = chars.as_str();
                let valid_boundary = tail.is_empty()
                    || tail.starts_with(' ')
                    || tail.starts_with('(')
                    || tail.starts_with('[')
                    || tail.starts_with('【')
                    || tail.starts_with('의')
                    || tail.starts_with(':');
                if valid_boundary {
                    match unit {
                        '편' => return Some(KoreanHeadingKind::Part),
                        '장' => return Some(KoreanHeadingKind::Chapter),
                        '절' => return Some(KoreanHeadingKind::SectionLegal),
                        '관' => return Some(KoreanHeadingKind::Subsection),
                        '조' => return Some(KoreanHeadingKind::Article),
                        _ => {}
                    }
                }
            }
        }
    }

    // 2. Fullwidth Roman numerals: Ⅰ. .. Ⅹ.
    let first = s.chars().next()?;
    if (0x2160..=0x216B).contains(&(first as u32)) {
        let rest = &s[first.len_utf8()..];
        if rest.starts_with(". ") || rest.starts_with('.') && rest.len() > 1 {
            return Some(KoreanHeadingKind::RomanDot);
        }
    }

    // 3. Circled numbers: ① .. ⑳ followed by space & text
    if is_circled_number(first) {
        let rest = &s[first.len_utf8()..];
        if rest.starts_with(' ') && !rest.trim().is_empty() {
            return Some(KoreanHeadingKind::CircledNumber);
        }
    }

    // 4. Parenthesized markers: `(1) ...`, `(가) ...`
    if let Some(inner) = s.strip_prefix('(')
        && let Some(close_idx) = inner.find(')')
    {
        let token = &inner[..close_idx];
        let after = &inner[close_idx + 1..];
        if after.starts_with(' ') && !after.trim().is_empty() {
            if !token.is_empty() && token.len() <= 3 && token.bytes().all(|b| b.is_ascii_digit()) {
                return Some(KoreanHeadingKind::ParenArabic);
            }
            let mut tc = token.chars();
            if let (Some(ch), None) = (tc.next(), tc.next())
                && is_korean_list_syllable(ch)
            {
                return Some(KoreanHeadingKind::ParenHangul);
            }
        }
    }

    // 5. Hangul list items: `가. ...` or `가) ...`
    if is_korean_list_syllable(first) {
        let rest = &s[first.len_utf8()..];
        if let Some(after) = rest.strip_prefix('.')
            && after.starts_with(' ')
            && !after.trim().is_empty()
        {
            return Some(KoreanHeadingKind::HangulDot);
        }
        if let Some(after) = rest.strip_prefix(')')
            && after.starts_with(' ')
            && !after.trim().is_empty()
        {
            return Some(KoreanHeadingKind::HangulParen);
        }
    }

    // 6. Arabic dot / multi-level decimal / right-paren: `1. ...`, `1.2 ...`, `1.2.3 ...`, `1) ...`
    if first.is_ascii_digit() {
        let mut idx = 0usize;
        let bytes = s.as_bytes();
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        // Guard against 4-digit years like "2026."
        if idx > 0 && idx <= 3 && idx < bytes.len() {
            if bytes[idx] == b')' {
                let after = &s[idx + 1..];
                if after.starts_with(' ') && !after.trim().is_empty() {
                    return Some(KoreanHeadingKind::ArabicParen);
                }
            } else if bytes[idx] == b'.' {
                // Check multi-level decimal like `1.2 ` or `1.2.3 ` or `1.2. `
                let mut cur = idx;
                let mut segments = 1u8;
                while cur < bytes.len() && bytes[cur] == b'.' {
                    let next_start = cur + 1;
                    let mut next_end = next_start;
                    while next_end < bytes.len() && bytes[next_end].is_ascii_digit() {
                        next_end += 1;
                    }
                    if next_end > next_start && next_end - next_start <= 3 {
                        segments = segments.saturating_add(1);
                        cur = next_end;
                    } else {
                        break;
                    }
                }
                if segments >= 2 {
                    // Optional trailing dot before space (`1.2. Title` or `1.2 Title`)
                    let tail = if cur < bytes.len() && bytes[cur] == b'.' {
                        &s[cur + 1..]
                    } else {
                        &s[cur..]
                    };
                    if tail.starts_with(' ') && !tail.trim().is_empty() {
                        return Some(KoreanHeadingKind::DecimalMulti(segments));
                    }
                } else {
                    // Single level: `1. Title` (must be followed by space, never `1.5%`)
                    let after = &s[idx + 1..];
                    if after.starts_with(' ') && !after.trim().is_empty() {
                        return Some(KoreanHeadingKind::ArabicDot);
                    }
                }
            }
        }
    }

    None
}

fn last_paragraph_coord(doc: &Document) -> (usize, usize) {
    for (s_idx, sec) in doc.sections.iter().enumerate().rev() {
        if !sec.paragraphs.is_empty() {
            return (s_idx, sec.paragraphs.len() - 1);
        }
    }
    (0, 0)
}

fn prev_paragraph_coord(doc: &Document, sec_idx: usize, para_idx: usize) -> Option<(usize, usize)> {
    if para_idx > 0 {
        return Some((sec_idx, para_idx - 1));
    }
    let mut s = sec_idx;
    while s > 0 {
        s -= 1;
        if let Some(sec) = doc.sections.get(s)
            && !sec.paragraphs.is_empty()
        {
            return Some((s, sec.paragraphs.len() - 1));
        }
    }
    None
}
