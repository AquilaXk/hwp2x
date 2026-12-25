//! Interactive Cursor, Selection, Hit-Testing, and Word/Paragraph Navigation.
//!
//! Powered by [`crate::paint::TextSourceTable`] to provide bidirectional mapping between
//! logical document coordinates (`CaretPos`) and visual page coordinates (`CaretRect`,
//! `SelectionRect`) for interactive WASM and desktop editors.

use crate::document_core::CaretPosition;
use crate::model::Document;
use crate::paint::{
    HitTestResult, LogicalPos, PaintOp, ReplayPlane, SelectionRect, TextSourceTable, VisualGlyphBox,
};
use crate::renderer::pagination::LayoutPage;
use serde::{Deserialize, Serialize};

/// Canonical interactive caret position in logical document coordinates.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub struct CaretPos {
    pub section: usize,
    pub paragraph: usize,
    pub char_offset: usize,
}

impl CaretPos {
    pub const fn new(section: usize, paragraph: usize, char_offset: usize) -> Self {
        Self {
            section,
            paragraph,
            char_offset,
        }
    }

    pub const fn to_logical(self) -> LogicalPos {
        LogicalPos::new(self.section, self.paragraph, self.char_offset)
    }

    pub const fn from_logical(pos: LogicalPos) -> Self {
        Self {
            section: pos.section_idx,
            paragraph: pos.para_idx,
            char_offset: pos.char_offset,
        }
    }
}

impl From<CaretPosition> for CaretPos {
    fn from(c: CaretPosition) -> Self {
        Self {
            section: c.section,
            paragraph: c.paragraph,
            char_offset: c.char_offset,
        }
    }
}

impl From<CaretPos> for CaretPosition {
    fn from(c: CaretPos) -> Self {
        Self {
            section: c.section,
            paragraph: c.paragraph,
            char_offset: c.char_offset,
        }
    }
}

/// Visual bounding rectangle for a rendered caret on a page (CSS/layout px).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaretRect {
    pub page_idx: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub baseline_y: f64,
}

/// Ordered logical text selection range `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextRange {
    pub start: CaretPos,
    pub end: CaretPos,
}

impl TextRange {
    pub fn normalized(a: CaretPos, b: CaretPos) -> Self {
        if a <= b {
            Self { start: a, end: b }
        } else {
            Self { start: b, end: a }
        }
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }
}

/// Build a bidirectional [`TextSourceTable`] aligning paginated [`LayoutPage`] text runs
/// back to logical `(section, paragraph, char_offset)` coordinates in `doc`.
pub fn build_text_source_table(doc: &Document, pages: &[LayoutPage]) -> TextSourceTable {
    let mut table = TextSourceTable::new();

    // Flatten non-empty body paragraphs with their `(section, para, text)`.
    let mut para_streams: Vec<(usize, usize, String, usize)> = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let txt = para.plain_text();
            para_streams.push((s_idx, p_idx, txt, 0));
        }
    }

    let mut stream_cursor = 0usize;

    for page in pages {
        for (plane, op) in &page.paint_ops {
            if *plane != ReplayPlane::Body {
                continue;
            }
            if let PaintOp::TextRun {
                x,
                y,
                text,
                font_size_px,
                width_px,
                ..
            } = op
            {
                if text.is_empty() {
                    continue;
                }
                let run_chars: Vec<char> = text.chars().collect();
                let char_len = run_chars.len();
                let (sec_idx, para_idx, char_offset) =
                    match_run_to_paragraph(&mut para_streams, &mut stream_cursor, text);

                let fs = font_size_px.max(6.0);
                let top_y = (y - fs * 0.85).max(0.0);
                let height = fs * 1.2;
                let effective_w = if *width_px > 0.5 {
                    *width_px
                } else {
                    estimate_run_width(&run_chars, fs)
                };
                let char_offsets_x = compute_char_offsets_x(&run_chars, effective_w);

                table.push_box(VisualGlyphBox {
                    id: crate::paint::TextSourceId(0),
                    page_idx: page.page_index,
                    x: *x,
                    y: top_y,
                    width: effective_w,
                    height,
                    baseline_y: *y,
                    text: text.clone(),
                    logical_start: LogicalPos::new(sec_idx, para_idx, char_offset),
                    char_len,
                    char_offsets_x: Some(char_offsets_x),
                    is_rtl: false,
                    ends_line: false,
                    ends_paragraph: false,
                });
            }
        }
    }

    table
}

fn match_run_to_paragraph(
    streams: &mut [(usize, usize, String, usize)],
    cursor: &mut usize,
    run_text: &str,
) -> (usize, usize, usize) {
    let trimmed_run = run_text.trim();
    let run_char_len = run_text.chars().count();

    // Search forward from `cursor` to find the paragraph containing `run_text`.
    for (idx, (sec, para, full_text, char_pos)) in streams.iter_mut().enumerate().skip(*cursor) {
        let byte_start = char_offset_to_byte(full_text, *char_pos);
        let remaining = &full_text[byte_start..];
        if remaining.is_empty() {
            continue;
        }
        if let Some(rel_byte) = remaining.find(run_text) {
            let match_char_off = *char_pos + remaining[..rel_byte].chars().count();
            *char_pos = match_char_off + run_char_len;
            *cursor = idx;
            return (*sec, *para, match_char_off);
        }
        if !trimmed_run.is_empty()
            && let Some(rel_byte) = remaining.find(trimmed_run)
        {
            let match_char_off = *char_pos + remaining[..rel_byte].chars().count();
            *char_pos = match_char_off + trimmed_run.chars().count();
            *cursor = idx;
            return (*sec, *para, match_char_off);
        }
    }

    // Fallback: associate with current cursor paragraph (e.g. table cell or header run).
    if let Some((sec, para, _, char_pos)) = streams.get_mut(*cursor) {
        let off = *char_pos;
        *char_pos += run_char_len;
        (*sec, *para, off)
    } else {
        (0, 0, 0)
    }
}

fn char_offset_to_byte(s: &str, char_off: usize) -> usize {
    s.char_indices()
        .nth(char_off)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn char_weight(ch: char) -> f64 {
    let cp = ch as u32;
    if ch.is_whitespace() {
        0.35
    } else if (0xAC00..=0xD7A3).contains(&cp)
        || (0x4E00..=0x9FFF).contains(&cp)
        || (0x3040..=0x30FF).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
    {
        1.0
    } else {
        0.55
    }
}

fn estimate_run_width(chars: &[char], font_size_px: f64) -> f64 {
    chars.iter().map(|&c| char_weight(c) * font_size_px).sum()
}

fn compute_char_offsets_x(chars: &[char], total_width: f64) -> Vec<f64> {
    let total_weight: f64 = chars.iter().map(|&c| char_weight(c)).sum();
    if total_weight <= 1e-9 {
        return vec![0.0; chars.len() + 1];
    }
    let mut offsets = Vec::with_capacity(chars.len() + 1);
    offsets.push(0.0);
    let mut accum = 0.0;
    for &ch in chars {
        accum += char_weight(ch);
        offsets.push((accum / total_weight) * total_width);
    }
    offsets
}

/// Hit-test a visual point `(x, y)` on `page` into a logical [`CaretPos`].
pub fn hit_test_point(table: &TextSourceTable, page: usize, x: f64, y: f64) -> Option<CaretPos> {
    table
        .hit_test(page, x, y)
        .map(|res| CaretPos::from_logical(res.logical_pos))
}

/// Detailed hit-test returning the full [`HitTestResult`] (including distance & exact-hit flag).
pub fn hit_test_point_detailed(
    table: &TextSourceTable,
    page: usize,
    x: f64,
    y: f64,
) -> Option<HitTestResult> {
    table.hit_test(page, x, y)
}

/// Compute visual [`CaretRect`] geometry for a logical [`CaretPos`].
pub fn caret_geometry(table: &TextSourceTable, pos: CaretPos) -> Option<CaretRect> {
    let logical = pos.to_logical();
    let entry = table.lookup_logical(logical)?;
    let local_idx = pos
        .char_offset
        .saturating_sub(entry.logical_start.char_offset)
        .min(entry.char_len);
    let cx = entry.x_for_char_index(local_idx);
    Some(CaretRect {
        page_idx: entry.page_idx,
        x: cx,
        y: entry.y,
        width: 1.5,
        height: entry.height,
        baseline_y: entry.baseline_y,
    })
}

/// Compute ordered visual highlight rectangles spanning `[start, end)` across lines/pages.
pub fn selection_rects(
    table: &TextSourceTable,
    start: CaretPos,
    end: CaretPos,
) -> Vec<SelectionRect> {
    table.selection_rects(start.to_logical(), end.to_logical())
}

/// Extract plain text covered by logical range `[start, end)` from `table`.
pub fn extract_selected_text(table: &TextSourceTable, start: CaretPos, end: CaretPos) -> String {
    table.extract_text(start.to_logical(), end.to_logical())
}

// ---------------------------------------------------------------------------
// Word & Paragraph Boundary Navigation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Word,
    Punct,
}

fn classify_nav_char(c: char) -> CharClass {
    if c.is_whitespace() {
        CharClass::Whitespace
    } else if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

fn paragraph_chars(doc: &Document, section: usize, paragraph: usize) -> Vec<char> {
    doc.sections
        .get(section)
        .and_then(|s| s.paragraphs.get(paragraph))
        .map(|p| p.plain_text().chars().collect())
        .unwrap_or_default()
}

/// Returns all valid character-boundary caret stops (`0..=char_len`) for a paragraph.
pub fn caret_stops(doc: &Document, section: usize, paragraph: usize) -> Vec<usize> {
    let len = paragraph_chars(doc, section, paragraph).len();
    (0..=len).collect()
}

/// Move caret one word to the left (crossing paragraph/section boundaries cleanly).
pub fn move_word_left(doc: &Document, pos: CaretPos) -> CaretPos {
    let chars = paragraph_chars(doc, pos.section, pos.paragraph);
    let mut off = pos.char_offset.min(chars.len());
    if off == 0 {
        if pos.paragraph > 0 {
            let prev_len = paragraph_chars(doc, pos.section, pos.paragraph - 1).len();
            return CaretPos::new(pos.section, pos.paragraph - 1, prev_len);
        } else if pos.section > 0 {
            let prev_sec = pos.section - 1;
            let last_p = doc.sections[prev_sec].paragraphs.len().saturating_sub(1);
            let prev_len = paragraph_chars(doc, prev_sec, last_p).len();
            return CaretPos::new(prev_sec, last_p, prev_len);
        }
        return CaretPos::new(0, 0, 0);
    }

    // Skip preceding whitespace.
    while off > 0 && classify_nav_char(chars[off - 1]) == CharClass::Whitespace {
        off -= 1;
    }
    if off == 0 {
        return CaretPos::new(pos.section, pos.paragraph, 0);
    }
    let cls = classify_nav_char(chars[off - 1]);
    while off > 0 && classify_nav_char(chars[off - 1]) == cls {
        off -= 1;
    }
    CaretPos::new(pos.section, pos.paragraph, off)
}

/// Move caret one word to the right (crossing paragraph/section boundaries cleanly).
pub fn move_word_right(doc: &Document, pos: CaretPos) -> CaretPos {
    let chars = paragraph_chars(doc, pos.section, pos.paragraph);
    let mut off = pos.char_offset.min(chars.len());
    if off >= chars.len() {
        if let Some(sec) = doc.sections.get(pos.section)
            && pos.paragraph + 1 < sec.paragraphs.len()
        {
            return CaretPos::new(pos.section, pos.paragraph + 1, 0);
        } else if pos.section + 1 < doc.sections.len() {
            return CaretPos::new(pos.section + 1, 0, 0);
        }
        return CaretPos::new(pos.section, pos.paragraph, chars.len());
    }

    let cls = classify_nav_char(chars[off]);
    while off < chars.len() && classify_nav_char(chars[off]) == cls {
        off += 1;
    }
    while off < chars.len() && classify_nav_char(chars[off]) == CharClass::Whitespace {
        off += 1;
    }
    CaretPos::new(pos.section, pos.paragraph, off)
}

/// Select the word (or contiguous token) surrounding `pos`.
pub fn select_word(doc: &Document, pos: CaretPos) -> TextRange {
    let chars = paragraph_chars(doc, pos.section, pos.paragraph);
    if chars.is_empty() {
        return TextRange {
            start: CaretPos::new(pos.section, pos.paragraph, 0),
            end: CaretPos::new(pos.section, pos.paragraph, 0),
        };
    }
    let idx = if pos.char_offset >= chars.len() {
        chars.len() - 1
    } else {
        pos.char_offset
    };
    let cls = classify_nav_char(chars[idx]);
    let mut start = idx;
    while start > 0 && classify_nav_char(chars[start - 1]) == cls {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < chars.len() && classify_nav_char(chars[end]) == cls {
        end += 1;
    }
    TextRange {
        start: CaretPos::new(pos.section, pos.paragraph, start),
        end: CaretPos::new(pos.section, pos.paragraph, end),
    }
}

/// Select the entire paragraph containing `pos`.
pub fn select_paragraph(doc: &Document, pos: CaretPos) -> TextRange {
    let len = paragraph_chars(doc, pos.section, pos.paragraph).len();
    TextRange {
        start: CaretPos::new(pos.section, pos.paragraph, 0),
        end: CaretPos::new(pos.section, pos.paragraph, len),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_core::builder::DocumentBuilder;

    #[test]
    fn hit_test_caret_geometry_and_selection_rects_work_end_to_end() {
        let core = DocumentBuilder::new()
            .paragraph("Hello clean-room editor world")
            .paragraph("두번째 문단 테스트")
            .build_core();
        let pages = core.layout_pages();
        let table = build_text_source_table(core.document(), &pages);
        assert!(
            !table.is_empty(),
            "text source table should index rendered runs"
        );

        // Locate caret rect for paragraph 0, char 6 ("clean-room")
        let pos = CaretPos::new(0, 0, 6);
        let rect = caret_geometry(&table, pos).expect("caret rect should resolve");
        assert_eq!(rect.page_idx, 0);
        assert!(rect.height > 0.0);

        // Hit-testing right at the caret geometry should map back to the same paragraph & nearby char
        let hit = hit_test_point(&table, rect.page_idx, rect.x, rect.y + rect.height * 0.5)
            .expect("hit test should succeed");
        assert_eq!(hit.section, 0);
        assert_eq!(hit.paragraph, 0);
        assert!((hit.char_offset as isize - 6).abs() <= 1);

        // Selection rects across paragraph 0..1
        let rects = selection_rects(&table, CaretPos::new(0, 0, 0), CaretPos::new(0, 1, 3));
        assert!(!rects.is_empty());
        let extracted =
            extract_selected_text(&table, CaretPos::new(0, 0, 0), CaretPos::new(0, 0, 5));
        assert_eq!(extracted, "Hello");
    }

    #[test]
    fn word_and_paragraph_boundary_navigation() {
        let doc = DocumentBuilder::new()
            .paragraph("alpha beta gamma")
            .paragraph("한글 단어 이동")
            .build();

        let p0 = CaretPos::new(0, 0, 0);
        let p1 = move_word_right(&doc, p0);
        assert_eq!(p1.char_offset, 6); // start of "beta"
        let p2 = move_word_right(&doc, p1);
        assert_eq!(p2.char_offset, 11); // start of "gamma"
        let p3 = move_word_right(&doc, p2);
        assert_eq!(p3.char_offset, 16); // end of para 0
        let p4 = move_word_right(&doc, p3);
        assert_eq!(p4, CaretPos::new(0, 1, 0)); // crosses into para 1

        let back = move_word_left(&doc, p4);
        assert_eq!(back, CaretPos::new(0, 0, 16));
        let back_word = move_word_left(&doc, back);
        assert_eq!(back_word, CaretPos::new(0, 0, 11));

        let w = select_word(&doc, CaretPos::new(0, 0, 7)); // inside "beta"
        assert_eq!(w.start, CaretPos::new(0, 0, 6));
        assert_eq!(w.end, CaretPos::new(0, 0, 10));

        let pr = select_paragraph(&doc, CaretPos::new(0, 1, 2));
        assert_eq!(pr.start, CaretPos::new(0, 1, 0));
        assert_eq!(pr.end, CaretPos::new(0, 1, 8));
    }
}
