//! Pure-Rust Patience + Myers O(ND) Structural Sequence Differ, Move Detector,
//! UTF-8 Grapheme/Word Tokenizer, and Granular Run-Level Diff Engine.
//!
//! Zero `unsafe`, zero `std::time` (100% `wasm32`-safe), strictly deterministic
//! via `BTreeMap`/`BTreeSet` ordering.

use crate::model::docinfo::{CharShape, DocInfo};
use crate::model::paragraph::{
    ChartKind, ChartObject, EmfObject, EquationObject, FieldControl, FieldKind, FootnoteObject,
    InlineControl, LineSeg, Paragraph, PictureObject, Run, ShapeKind, ShapeObject, TextBoxObject,
};
use crate::model::preservation::sha256_digest;
use crate::model::table::{
    Table, TableCell, TablePageBreak, TableRow, TextWrapMode, VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ── Configuration ───────────────────────────────────────────────────────────

/// Configuration governing Patience + Myers sequence alignment and move detection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequenceDiffConfig {
    /// Use Patience unique-element anchors (LIS) before falling back to Myers O(ND).
    pub use_patience_anchors: bool,
    /// Enable post-pass move detection separating `Move` from `Delete` + `Insert`.
    pub detect_moves: bool,
    /// Minimum similarity score in `[0.0, 1.0]` for fuzzy move / modify pairing.
    pub move_similarity_threshold: f64,
    /// Minimum similarity score in `[0.0, 1.0]` for pairing adjacent delete+insert as `Modify`.
    pub modify_similarity_threshold: f64,
    /// Upper bound on Myers edit distance `D` before switching to bounded fallback.
    pub max_myers_d: usize,
    /// Prefer word-level tokenization over grapheme-cluster tokenization for run text diffs.
    pub word_level_text_diff: bool,
}

impl Default for SequenceDiffConfig {
    fn default() -> Self {
        Self {
            use_patience_anchors: true,
            detect_moves: true,
            move_similarity_threshold: 0.85,
            modify_similarity_threshold: 0.35,
            max_myers_d: 2048,
            word_level_text_diff: true,
        }
    }
}

// ── Content Fingerprinting ──────────────────────────────────────────────────

/// Collision-resistant structural content fingerprint (`FNV-1a 64-bit` + truncated `SHA-256`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct ContentFingerprint {
    pub fnv1a_64: u64,
    pub sha256_prefix: [u8; 8],
    pub byte_len: u32,
}

impl ContentFingerprint {
    /// Compute a deterministic fingerprint for raw bytes.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let fnv1a_64 = fnv1a_64(bytes);
        let full = sha256_digest(bytes);
        let mut sha256_prefix = [0u8; 8];
        sha256_prefix.copy_from_slice(&full[..8]);
        Self {
            fnv1a_64,
            sha256_prefix,
            byte_len: bytes.len().min(u32::MAX as usize) as u32,
        }
    }

    /// Compute a deterministic fingerprint for a UTF-8 string.
    pub fn for_str(s: &str) -> Self {
        Self::from_bytes(s.as_bytes())
    }
}

impl From<&str> for ContentFingerprint {
    fn from(s: &str) -> Self {
        Self::for_str(s)
    }
}

/// Deterministic 64-bit FNV-1a hash.
#[inline]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(PRIME);
    }
    h
}

/// Byte sink helper for deterministic structural hashing.
#[derive(Debug, Default)]
pub(crate) struct HashBuffer {
    buf: Vec<u8>,
}

impl HashBuffer {
    pub(crate) fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    #[inline]
    pub(crate) fn push_bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    #[inline]
    pub(crate) fn push_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    pub(crate) fn push_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    #[inline]
    pub(crate) fn push_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub(crate) fn push_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub(crate) fn push_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub(crate) fn push_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub(crate) fn push_f64(&mut self, v: f64) {
        let bits = canonical_f64_bits(v);
        self.buf.extend_from_slice(&bits.to_le_bytes());
    }

    #[inline]
    pub(crate) fn push_str(&mut self, s: &str) {
        self.push_u32(s.len() as u32);
        self.push_bytes(s.as_bytes());
    }

    #[inline]
    pub(crate) fn push_unit(&mut self, u: HwpUnit) {
        self.push_i32(u.raw());
    }

    #[inline]
    pub(crate) fn push_color(&mut self, c: ColorRef) {
        self.push_bytes(&[c.r, c.g, c.b]);
    }

    #[inline]
    pub(crate) fn push_opt_color(&mut self, c: Option<ColorRef>) {
        match c {
            Some(col) => {
                self.push_u8(1);
                self.push_color(col);
            }
            None => self.push_u8(0),
        }
    }

    #[inline]
    pub(crate) fn push_margins(&mut self, m: Margins) {
        self.push_unit(m.left);
        self.push_unit(m.right);
        self.push_unit(m.top);
        self.push_unit(m.bottom);
    }

    pub(crate) fn finish_fingerprint(&self) -> ContentFingerprint {
        ContentFingerprint::from_bytes(&self.buf)
    }

    pub(crate) fn finish_sha256(&self) -> [u8; 32] {
        sha256_digest(&self.buf)
    }
}

/// Canonicalize `f64` bit patterns (`-0.0 -> +0.0`, all NaNs -> quiet canonical NaN).
#[inline]
pub fn canonical_f64_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0f64.to_bits()
    } else if v.is_nan() {
        0x7ff8_0000_0000_0000u64
    } else {
        v.to_bits()
    }
}

fn feed_line_seg(h: &mut HashBuffer, seg: &LineSeg) {
    h.push_u32(seg.text_start_pos);
    h.push_unit(seg.vpos);
    h.push_unit(seg.line_height);
    h.push_unit(seg.text_height);
    h.push_unit(seg.baseline_distance);
    h.push_unit(seg.line_spacing);
    h.push_unit(seg.column_start_x);
    h.push_unit(seg.segment_width);
    h.push_u32(seg.flags);
}

fn feed_wrap_mode(h: &mut HashBuffer, wm: TextWrapMode) {
    let code: u8 = match wm {
        TextWrapMode::Square => 0,
        TextWrapMode::Tight => 1,
        TextWrapMode::Through => 2,
        TextWrapMode::TopAndBottom => 3,
        TextWrapMode::BehindText => 4,
        TextWrapMode::InFrontOfText => 5,
    };
    h.push_u8(code);
}

fn feed_vertical_align(h: &mut HashBuffer, va: VerticalAlign) {
    let code: u8 = match va {
        VerticalAlign::Top => 0,
        VerticalAlign::Center => 1,
        VerticalAlign::Bottom => 2,
    };
    h.push_u8(code);
}

fn feed_table_page_break(h: &mut HashBuffer, pb: TablePageBreak) {
    let code: u8 = match pb {
        TablePageBreak::None => 0,
        TablePageBreak::Cell => 1,
        TablePageBreak::Table => 2,
    };
    h.push_u8(code);
}

fn feed_field_control(h: &mut HashBuffer, f: &FieldControl) {
    h.push_bytes(b"FLD");
    match &f.kind {
        FieldKind::ClickHere => h.push_u8(0),
        FieldKind::Hyperlink => h.push_u8(1),
        FieldKind::Bookmark => h.push_u8(2),
        FieldKind::Formula => h.push_u8(3),
        FieldKind::Date => h.push_u8(4),
        FieldKind::PageNum => h.push_u8(5),
        FieldKind::Unknown(s) => {
            h.push_u8(6);
            h.push_str(s);
        }
    }
    h.push_str(&f.name);
    h.push_str(&f.command);
    h.push_str(&f.instruction);
    h.push_str(&f.text);
}

fn feed_equation(h: &mut HashBuffer, eq: &EquationObject) {
    h.push_bytes(b"EQN");
    h.push_str(&eq.script);
    h.push_unit(eq.base_size);
    h.push_color(eq.color);
    h.push_unit(eq.width);
    h.push_unit(eq.height);
    h.push_bool(eq.treat_as_char);
}

fn feed_picture(h: &mut HashBuffer, pic: &PictureObject) {
    h.push_bytes(b"PIC");
    h.push_u16(pic.bin_item_id);
    h.push_unit(pic.width);
    h.push_unit(pic.height);
    h.push_bool(pic.treat_as_char);
    feed_wrap_mode(h, pic.wrap_mode);
    h.push_str(&pic.alt_text);
}

fn feed_emf(h: &mut HashBuffer, emf: &EmfObject) {
    h.push_bytes(b"EMF");
    h.push_u16(emf.bin_item_id);
    h.push_unit(emf.width);
    h.push_unit(emf.height);
}

fn feed_shape(h: &mut HashBuffer, sh: &ShapeObject, include_non_content: bool) {
    h.push_bytes(b"SHP");
    let k: u8 = match sh.kind {
        ShapeKind::Rectangle => 0,
        ShapeKind::Ellipse => 1,
        ShapeKind::Line => 2,
        ShapeKind::Polygon => 3,
        ShapeKind::Arc => 4,
        ShapeKind::Curve => 5,
    };
    h.push_u8(k);
    h.push_unit(sh.width);
    h.push_unit(sh.height);
    h.push_unit(sh.x_offset);
    h.push_unit(sh.y_offset);
    h.push_color(sh.stroke_color);
    h.push_unit(sh.stroke_width);
    h.push_opt_color(sh.fill_color);
    h.push_u32(sh.points.len() as u32);
    for &(x, y) in &sh.points {
        h.push_unit(x);
        h.push_unit(y);
    }
    h.push_bool(sh.treat_as_char);
    feed_wrap_mode(h, sh.wrap_mode);
    h.push_u32(sh.paragraphs.len() as u32);
    for p in &sh.paragraphs {
        feed_paragraph(h, p, include_non_content);
    }
}

fn feed_text_box(h: &mut HashBuffer, tb: &TextBoxObject, include_non_content: bool) {
    h.push_bytes(b"TBX");
    h.push_unit(tb.width);
    h.push_unit(tb.height);
    h.push_u16(tb.border_fill_id);
    h.push_bool(tb.treat_as_char);
    feed_wrap_mode(h, tb.wrap_mode);
    h.push_u32(tb.paragraphs.len() as u32);
    for p in &tb.paragraphs {
        feed_paragraph(h, p, include_non_content);
    }
}

fn feed_footnote(h: &mut HashBuffer, note: &FootnoteObject, include_non_content: bool) {
    h.push_bytes(b"FNT");
    h.push_u16(note.number);
    h.push_bool(note.is_endnote);
    h.push_u32(note.paragraphs.len() as u32);
    for p in &note.paragraphs {
        feed_paragraph(h, p, include_non_content);
    }
}

fn feed_chart(h: &mut HashBuffer, chart: &ChartObject) {
    h.push_bytes(b"CHT");
    h.push_str(&chart.title);
    let ck: u8 = match chart.kind {
        ChartKind::Column => 0,
        ChartKind::Bar => 1,
        ChartKind::Line => 2,
        ChartKind::Pie => 3,
    };
    h.push_u8(ck);
    h.push_u32(chart.categories.len() as u32);
    for c in &chart.categories {
        h.push_str(c);
    }
    h.push_u32(chart.series.len() as u32);
    for s in &chart.series {
        h.push_str(&s.name);
        h.push_u32(s.values.len() as u32);
        for &v in &s.values {
            h.push_f64(v);
        }
        h.push_opt_color(s.color);
    }
    h.push_unit(chart.width);
    h.push_unit(chart.height);
}

pub(crate) fn feed_table_cell(h: &mut HashBuffer, cell: &TableCell, include_non_content: bool) {
    h.push_bytes(b"CEL");
    if include_non_content {
        h.push_u16(cell.col);
        h.push_u16(cell.row);
    }
    h.push_u16(cell.col_span);
    h.push_u16(cell.row_span);
    h.push_unit(cell.width);
    h.push_unit(cell.height);
    h.push_u16(cell.border_fill_id);
    h.push_margins(cell.margin);
    feed_vertical_align(h, cell.vertical_align);
    h.push_bool(cell.is_header);
    match &cell.formula {
        Some(f) => {
            h.push_u8(1);
            h.push_str(f);
        }
        None => h.push_u8(0),
    }
    h.push_u32(cell.paragraphs.len() as u32);
    for p in &cell.paragraphs {
        feed_paragraph(h, p, include_non_content);
    }
}

pub(crate) fn feed_table_row(h: &mut HashBuffer, row: &TableRow, include_non_content: bool) {
    h.push_bytes(b"ROW");
    h.push_u32(row.cells.len() as u32);
    for cell in &row.cells {
        feed_table_cell(h, cell, include_non_content);
    }
}

pub(crate) fn feed_table(h: &mut HashBuffer, table: &Table, include_non_content: bool) {
    h.push_bytes(b"TBL");
    if include_non_content {
        h.push_u32(table.id);
    }
    h.push_u16(table.row_count);
    h.push_u16(table.col_count);
    h.push_unit(table.width);
    h.push_unit(table.height);
    h.push_unit(table.cell_spacing);
    feed_table_page_break(h, table.page_break);
    h.push_bool(table.repeat_header);
    h.push_bool(table.treat_as_char);
    feed_wrap_mode(h, table.wrap_mode);
    h.push_margins(table.outer_margin);
    h.push_u16(table.border_fill_id);
    h.push_u32(table.rows.len() as u32);
    for row in &table.rows {
        feed_table_row(h, row, include_non_content);
    }
}

pub(crate) fn feed_inline_control(
    h: &mut HashBuffer,
    ctrl: &InlineControl,
    include_non_content: bool,
) {
    match ctrl {
        InlineControl::Table(t) => {
            h.push_u8(1);
            feed_table(h, t, include_non_content);
        }
        InlineControl::Equation(eq) => {
            h.push_u8(2);
            feed_equation(h, eq);
        }
        InlineControl::Picture(pic) => {
            h.push_u8(3);
            feed_picture(h, pic);
        }
        InlineControl::Shape(sh) => {
            h.push_u8(4);
            feed_shape(h, sh, include_non_content);
        }
        InlineControl::TextBox(tb) => {
            h.push_u8(5);
            feed_text_box(h, tb, include_non_content);
        }
        InlineControl::Field(f) => {
            h.push_u8(6);
            feed_field_control(h, f);
        }
        InlineControl::Footnote(note) => {
            h.push_u8(7);
            feed_footnote(h, note, include_non_content);
        }
        InlineControl::Chart(ch) => {
            h.push_u8(8);
            feed_chart(h, ch);
        }
        InlineControl::Emf(emf) => {
            h.push_u8(9);
            feed_emf(h, emf);
        }
        InlineControl::Tab => h.push_u8(10),
        InlineControl::LineBreak => h.push_u8(11),
        InlineControl::PageBreak => h.push_u8(12),
        InlineControl::ColumnBreak => h.push_u8(13),
    }
}

pub(crate) fn feed_run(h: &mut HashBuffer, run: &Run, include_non_content: bool) {
    h.push_bytes(b"RUN");
    if include_non_content {
        h.push_u16(run.char_shape_id);
    }
    h.push_str(&run.text);
    match &run.control {
        Some(ctrl) => {
            h.push_u8(1);
            feed_inline_control(h, ctrl, include_non_content);
        }
        None => h.push_u8(0),
    }
}

pub(crate) fn feed_paragraph(h: &mut HashBuffer, para: &Paragraph, include_non_content: bool) {
    h.push_bytes(b"PAR");
    if include_non_content {
        h.push_u32(para.id);
        h.push_u16(para.para_shape_id);
        h.push_u16(para.style_id);
        h.push_bool(para.page_break);
        h.push_bool(para.column_break);
    }
    h.push_u32(para.runs.len() as u32);
    for run in &para.runs {
        feed_run(h, run, include_non_content);
    }
    if include_non_content {
        h.push_u32(para.line_segs.len() as u32);
        for seg in &para.line_segs {
            feed_line_seg(h, seg);
        }
    }
}

/// Content-focused paragraph fingerprint (ignores volatile IDs & `line_segs`, suitable for
/// Patience alignment and move detection).
pub fn fingerprint_paragraph_content(para: &Paragraph) -> ContentFingerprint {
    let mut h = HashBuffer::with_capacity(128);
    feed_paragraph(&mut h, para, false);
    h.finish_fingerprint()
}

/// Exact structural paragraph fingerprint (includes all fields, `id`, `para_shape_id`, `line_segs`).
pub fn fingerprint_paragraph_exact(para: &Paragraph) -> ContentFingerprint {
    let mut h = HashBuffer::with_capacity(160);
    feed_paragraph(&mut h, para, true);
    h.finish_fingerprint()
}

/// Content-focused table row fingerprint (ignores cell `row`/`col` coordinate indices so moved rows match).
pub fn fingerprint_table_row_content(row: &TableRow) -> ContentFingerprint {
    let mut h = HashBuffer::with_capacity(128);
    feed_table_row(&mut h, row, false);
    h.finish_fingerprint()
}

/// Exact table row fingerprint.
pub fn fingerprint_table_row_exact(row: &TableRow) -> ContentFingerprint {
    let mut h = HashBuffer::with_capacity(160);
    feed_table_row(&mut h, row, true);
    h.finish_fingerprint()
}

/// Exact run fingerprint.
pub fn fingerprint_run_exact(run: &Run) -> ContentFingerprint {
    let mut h = HashBuffer::with_capacity(64);
    feed_run(&mut h, run, true);
    h.finish_fingerprint()
}

/// Content-focused run fingerprint (ignores `char_shape_id` so formatting-only edits align as `Modify`).
pub fn fingerprint_run_content(run: &Run) -> ContentFingerprint {
    let mut h = HashBuffer::with_capacity(64);
    feed_run(&mut h, run, false);
    h.finish_fingerprint()
}

// ── UTF-8 Grapheme Cluster & Word Tokenization ──────────────────────────────

/// A slice token within a UTF-8 string, recording exact byte span `[start..end]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextToken {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub kind: TokenKind,
}

/// Semantic category of a [`TextToken`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TokenKind {
    Word,
    Whitespace,
    Punctuation,
    Grapheme,
}

/// Segment a UTF-8 string into extended grapheme clusters (pure Rust, zero external crates).
///
/// Correctly groups:
/// - `CR + LF` (`\r\n`)
/// - Hangul Jamo sequences (`L* V+ T*`, `LV + T*`)
/// - Base scalar + combining marks (`Mn`/`Me`/`Mc`), variation selectors (`FE00..=FE0F`, `E0100..=E01EF`),
///   and emoji skin-tone modifiers (`1F3FB..=1F3FF`)
/// - Zero-Width Joiner (`U+200D`) emoji sequences
/// - Regional indicator flag pairs (`1F1E6..=1F1FF`)
pub fn segment_graphemes(s: &str) -> Vec<TextToken> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let start = chars[i].0;
        let first = chars[i].1;
        let mut j = i + 1;

        if (first == '\r' && j < chars.len() && chars[j].1 == '\n')
            || (is_regional_indicator(first)
                && j < chars.len()
                && is_regional_indicator(chars[j].1))
        {
            j += 1;
        } else {
            let mut prev = first;
            while j < chars.len() {
                let curr = chars[j].1;
                if is_grapheme_extend(curr) {
                    prev = curr;
                    j += 1;
                    continue;
                }
                if curr == '\u{200D}' {
                    // ZWJ joins with the following scalar if present
                    prev = curr;
                    j += 1;
                    if j < chars.len() {
                        prev = chars[j].1;
                        j += 1;
                    }
                    continue;
                }
                if is_hangul_continuation(prev, curr) {
                    prev = curr;
                    j += 1;
                    continue;
                }
                break;
            }
        }

        let end = if j < chars.len() { chars[j].0 } else { s.len() };
        tokens.push(TextToken {
            start,
            end,
            text: s[start..end].to_string(),
            kind: TokenKind::Grapheme,
        });
        i = j;
    }
    tokens
}

/// Segment a UTF-8 string into word, whitespace, and punctuation tokens suitable for
/// human-readable word-level diffing and 3-way run text merging.
pub fn tokenize_words(s: &str) -> Vec<TextToken> {
    if s.is_empty() {
        return Vec::new();
    }
    let graphemes = segment_graphemes(s);
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < graphemes.len() {
        let cat = classify_grapheme(&graphemes[i].text);
        let start = graphemes[i].start;
        let mut end = graphemes[i].end;
        let mut j = i + 1;
        if cat == TokenKind::Word || cat == TokenKind::Whitespace {
            while j < graphemes.len() && classify_grapheme(&graphemes[j].text) == cat {
                end = graphemes[j].end;
                j += 1;
            }
        }
        out.push(TextToken {
            start,
            end,
            text: s[start..end].to_string(),
            kind: cat,
        });
        i = j;
    }
    out
}

fn classify_grapheme(g: &str) -> TokenKind {
    let Some(first) = g.chars().next() else {
        return TokenKind::Grapheme;
    };
    if first.is_whitespace() {
        TokenKind::Whitespace
    } else if first.is_alphanumeric() || is_hangul_or_cjk(first) || first == '_' {
        TokenKind::Word
    } else {
        TokenKind::Punctuation
    }
}

#[inline]
fn is_hangul_or_cjk(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0xAC00..=0xD7A3
            | 0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0x3040..=0x30FF
            | 0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
    )
}

#[inline]
fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

#[inline]
fn is_grapheme_extend(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x302A..=0x302F
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0100..=0xE01EF
    )
}

#[inline]
fn is_hangul_continuation(prev: char, curr: char) -> bool {
    let p = prev as u32;
    let c = curr as u32;
    let p_l = (0x1100..=0x115F).contains(&p) || (0xA960..=0xA97C).contains(&p);
    let p_v = (0x1160..=0x11A7).contains(&p) || (0xD7B0..=0xD7C6).contains(&p);
    let p_t = (0x11A8..=0x11FF).contains(&p) || (0xD7CB..=0xD7FB).contains(&p);
    let p_lv = (0xAC00..=0xD7A3).contains(&p) && (p - 0xAC00).is_multiple_of(28);
    let p_lvt = (0xAC00..=0xD7A3).contains(&p) && !(p - 0xAC00).is_multiple_of(28);

    let c_l = (0x1100..=0x115F).contains(&c) || (0xA960..=0xA97C).contains(&c);
    let c_v = (0x1160..=0x11A7).contains(&c) || (0xD7B0..=0xD7C6).contains(&c);
    let c_t = (0x11A8..=0x11FF).contains(&c) || (0xD7CB..=0xD7FB).contains(&c);

    (p_l && (c_l || c_v)) || ((p_lv || p_v) && (c_v || c_t)) || ((p_lvt || p_t) && c_t)
}

// ── Similarity Metrics ──────────────────────────────────────────────────────

/// Compute Sørensen–Dice similarity over token multisets in `[0.0, 1.0]`.
pub fn token_dice_similarity(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut counts_a: BTreeMap<&str, usize> = BTreeMap::new();
    for tok in a {
        *counts_a.entry(tok.as_str()).or_insert(0) += 1;
    }
    let mut intersection = 0usize;
    for tok in b {
        if let Some(c) = counts_a.get_mut(tok.as_str())
            && *c > 0
        {
            *c -= 1;
            intersection += 1;
        }
    }
    (2.0 * intersection as f64) / ((a.len() + b.len()) as f64)
}

/// Compute similarity between two UTF-8 strings using word tokens with character bigram fallback.
pub fn text_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let toks_a: Vec<String> = tokenize_words(a)
        .into_iter()
        .filter(|t| t.kind != TokenKind::Whitespace)
        .map(|t| t.text)
        .collect();
    let toks_b: Vec<String> = tokenize_words(b)
        .into_iter()
        .filter(|t| t.kind != TokenKind::Whitespace)
        .map(|t| t.text)
        .collect();
    let word_sim = token_dice_similarity(&toks_a, &toks_b);

    let chars_a: Vec<char> = a.chars().collect();
    let chars_b: Vec<char> = b.chars().collect();
    let bg_a: Vec<String> = if chars_a.len() >= 2 {
        chars_a
            .windows(2)
            .map(|w| {
                let mut s = String::with_capacity(8);
                s.push(w[0]);
                s.push(w[1]);
                s
            })
            .collect()
    } else {
        chars_a.iter().map(|c| c.to_string()).collect()
    };
    let bg_b: Vec<String> = if chars_b.len() >= 2 {
        chars_b
            .windows(2)
            .map(|w| {
                let mut s = String::with_capacity(8);
                s.push(w[0]);
                s.push(w[1]);
                s
            })
            .collect()
    } else {
        chars_b.iter().map(|c| c.to_string()).collect()
    };
    let bigram_sim = token_dice_similarity(&bg_a, &bg_b);
    0.55 * word_sim + 0.45 * bigram_sim
}

/// Compute structural similarity between two [`Paragraph`]s in `[0.0, 1.0]`.
pub fn paragraph_similarity(a: &Paragraph, b: &Paragraph) -> f64 {
    let fp_a = fingerprint_paragraph_content(a);
    let fp_b = fingerprint_paragraph_content(b);
    if fp_a == fp_b {
        return 1.0;
    }
    let text_a = a.plain_text();
    let text_b = b.plain_text();
    let has_table_a = a.tables().next().is_some();
    let has_table_b = b.tables().next().is_some();
    if has_table_a != has_table_b {
        return 0.0;
    }
    if has_table_a && has_table_b {
        let mut score = 0.5;
        if let (Some(ta), Some(tb)) = (a.tables().next(), b.tables().next()) {
            let row_ratio = if ta.rows.is_empty() && tb.rows.is_empty() {
                1.0
            } else {
                let mn = ta.rows.len().min(tb.rows.len()) as f64;
                let mx = ta.rows.len().max(tb.rows.len()).max(1) as f64;
                mn / mx
            };
            let cell_text_a: String = ta
                .rows
                .iter()
                .flat_map(|r| r.cells.iter())
                .map(TableCell::plain_text)
                .collect::<Vec<_>>()
                .join(" ");
            let cell_text_b: String = tb
                .rows
                .iter()
                .flat_map(|r| r.cells.iter())
                .map(TableCell::plain_text)
                .collect::<Vec<_>>()
                .join(" ");
            score = 0.25 + 0.25 * row_ratio + 0.50 * text_similarity(&cell_text_a, &cell_text_b);
        }
        return score;
    }
    if text_a.is_empty() && text_b.is_empty() {
        return if a.runs.len() == b.runs.len() {
            0.8
        } else {
            0.4
        };
    }
    text_similarity(&text_a, &text_b)
}

/// Compute structural similarity between two [`TableRow`]s in `[0.0, 1.0]`.
pub fn table_row_similarity(a: &TableRow, b: &TableRow) -> f64 {
    if fingerprint_table_row_content(a) == fingerprint_table_row_content(b) {
        return 1.0;
    }
    if a.cells.is_empty() && b.cells.is_empty() {
        return 1.0;
    }
    if a.cells.is_empty() || b.cells.is_empty() {
        return 0.0;
    }
    let text_a: String = a
        .cells
        .iter()
        .map(TableCell::plain_text)
        .collect::<Vec<_>>()
        .join(" | ");
    let text_b: String = b
        .cells
        .iter()
        .map(TableCell::plain_text)
        .collect::<Vec<_>>()
        .join(" | ");
    let len_ratio =
        a.cells.len().min(b.cells.len()) as f64 / a.cells.len().max(b.cells.len()) as f64;
    0.25 * len_ratio + 0.75 * text_similarity(&text_a, &text_b)
}

// ── Core Patience + Myers O(ND) Sequence Differ ─────────────────────────────

/// Raw LCS / edit operation produced before move & modify post-processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RawEditOp {
    Keep { old_idx: usize, new_idx: usize },
    Delete { old_idx: usize },
    Insert { new_idx: usize },
}

/// Enriched structural sequence edit after move detection and modify pairing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SeqEdit {
    Keep {
        old_idx: usize,
        new_idx: usize,
    },
    Delete {
        old_idx: usize,
    },
    Insert {
        new_idx: usize,
    },
    Move {
        old_idx: usize,
        new_idx: usize,
        similarity: f64,
        exact: bool,
    },
    Modify {
        old_idx: usize,
        new_idx: usize,
        similarity: f64,
    },
}

/// Full output of a Patience + Myers sequence diff with move/modify detection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SeqDiffResult {
    pub edits: Vec<SeqEdit>,
    pub lcs_len: usize,
    pub anchors_found: usize,
    pub moves_detected: usize,
    pub modifies_paired: usize,
}

/// Find unique common anchors between `old` and `new` and extract their Longest Increasing
/// Subsequence (Patience algorithm, O(M log M)).
pub fn patience_unique_anchors<K: Ord>(old: &[K], new: &[K]) -> Vec<(usize, usize)> {
    let mut old_pos: BTreeMap<&K, Option<usize>> = BTreeMap::new();
    for (i, k) in old.iter().enumerate() {
        old_pos
            .entry(k)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(i));
    }

    let mut new_pos: BTreeMap<&K, Option<usize>> = BTreeMap::new();
    for (j, k) in new.iter().enumerate() {
        new_pos
            .entry(k)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(j));
    }

    // Collect (old_idx, new_idx) pairs sorted by old_idx
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for (i, k) in old.iter().enumerate() {
        if let Some(Some(_)) = old_pos.get(k)
            && let Some(Some(j)) = new_pos.get(k)
        {
            candidates.push((i, *j));
        }
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    // Patience sorting LIS on candidate new_idx values
    let mut pile_tops: Vec<usize> = Vec::with_capacity(candidates.len());
    let mut pile_indices: Vec<usize> = Vec::with_capacity(candidates.len());
    let mut prev_link: Vec<Option<usize>> = vec![None; candidates.len()];

    for (idx, &(_, new_idx)) in candidates.iter().enumerate() {
        let pos = pile_tops.partition_point(|&val| val < new_idx);
        if pos > 0 {
            prev_link[idx] = Some(pile_indices[pos - 1]);
        }
        if pos == pile_tops.len() {
            pile_tops.push(new_idx);
            pile_indices.push(idx);
        } else {
            pile_tops[pos] = new_idx;
            pile_indices[pos] = idx;
        }
    }

    let mut lis = Vec::with_capacity(pile_indices.len());
    let mut cur = pile_indices.last().copied();
    while let Some(ci) = cur {
        lis.push(candidates[ci]);
        cur = prev_link[ci];
    }
    lis.reverse();
    lis
}

/// Compute a minimal raw edit script using Myers O(ND) shortest edit script algorithm,
/// with prefix/suffix trimming and graceful bounded fallback when `D > max_d`.
pub fn myers_diff<K: Eq>(old: &[K], new: &[K], max_d: usize) -> Vec<RawEditOp> {
    let n_total = old.len();
    let m_total = new.len();

    // Trim common prefix & suffix
    let mut prefix = 0usize;
    while prefix < n_total && prefix < m_total && old[prefix] == new[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix + prefix < n_total
        && suffix + prefix < m_total
        && old[n_total - 1 - suffix] == new[m_total - 1 - suffix]
    {
        suffix += 1;
    }

    let mut out = Vec::with_capacity(n_total.max(m_total));
    for i in 0..prefix {
        out.push(RawEditOp::Keep {
            old_idx: i,
            new_idx: i,
        });
    }

    let mid_old = &old[prefix..n_total - suffix];
    let mid_new = &new[prefix..m_total - suffix];
    let mid_ops = myers_core(mid_old, mid_new, max_d);
    for op in mid_ops {
        out.push(match op {
            RawEditOp::Keep { old_idx, new_idx } => RawEditOp::Keep {
                old_idx: old_idx + prefix,
                new_idx: new_idx + prefix,
            },
            RawEditOp::Delete { old_idx } => RawEditOp::Delete {
                old_idx: old_idx + prefix,
            },
            RawEditOp::Insert { new_idx } => RawEditOp::Insert {
                new_idx: new_idx + prefix,
            },
        });
    }

    let old_tail = n_total - suffix;
    let new_tail = m_total - suffix;
    for s in 0..suffix {
        out.push(RawEditOp::Keep {
            old_idx: old_tail + s,
            new_idx: new_tail + s,
        });
    }

    out
}

fn myers_core<K: Eq>(old: &[K], new: &[K], max_d: usize) -> Vec<RawEditOp> {
    let n = old.len();
    let m = new.len();

    if n == 0 {
        return (0..m).map(|j| RawEditOp::Insert { new_idx: j }).collect();
    }
    if m == 0 {
        return (0..n).map(|i| RawEditOp::Delete { old_idx: i }).collect();
    }

    let limit = (n + m).min(max_d);
    let offset = limit as isize;
    let v_len = 2 * limit + 1;
    let mut v: Vec<isize> = vec![0; v_len];
    let mut trace: Vec<Vec<isize>> = Vec::new();

    let mut found_d: Option<usize> = None;

    'outer: for d in 0..=limit {
        trace.push(v.clone());
        let d_isize = d as isize;
        let mut k = -d_isize;
        while k <= d_isize {
            let k_idx = (k + offset) as usize;
            let mut x = if k == -d_isize
                || (k != d_isize && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize])
            {
                v[(k + 1 + offset) as usize]
            } else {
                v[(k - 1 + offset) as usize] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[k_idx] = x;
            if (x as usize) >= n && (y as usize) >= m {
                found_d = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }

    let Some(final_d) = found_d else {
        // Fallback when edit distance exceeds `max_d`: delete old then insert new
        let mut fallback = Vec::with_capacity(n + m);
        for i in 0..n {
            fallback.push(RawEditOp::Delete { old_idx: i });
        }
        for j in 0..m {
            fallback.push(RawEditOp::Insert { new_idx: j });
        }
        return fallback;
    };

    // Backtrack from (n, m) through `trace`
    let mut ops_rev: Vec<RawEditOp> = Vec::with_capacity(n + m);
    let mut x = n as isize;
    let mut y = m as isize;

    for d in (1..=final_d).rev() {
        let prev_v = &trace[d];
        let k = x - y;
        let d_isize = d as isize;
        let prev_k = if k == -d_isize
            || (k != d_isize
                && prev_v[(k - 1 + offset) as usize] < prev_v[(k + 1 + offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + offset) as usize];
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops_rev.push(RawEditOp::Keep {
                old_idx: x as usize,
                new_idx: y as usize,
            });
        }

        if x == prev_x {
            y -= 1;
            ops_rev.push(RawEditOp::Insert {
                new_idx: y as usize,
            });
        } else {
            x -= 1;
            ops_rev.push(RawEditOp::Delete {
                old_idx: x as usize,
            });
        }
    }

    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        ops_rev.push(RawEditOp::Keep {
            old_idx: x as usize,
            new_idx: y as usize,
        });
    }

    ops_rev.reverse();
    ops_rev
}

/// Hybrid Patience + Myers raw sequence differ.
///
/// Finds unique common anchors via Patience LIS, recursively aligns gaps between anchors,
/// and delegates anchor-free spans to Myers O(ND). Returns `(ops, total_anchors_found)`.
pub fn patience_myers_raw<K: Ord>(
    old: &[K],
    new: &[K],
    config: &SequenceDiffConfig,
) -> (Vec<RawEditOp>, usize) {
    let mut ops = Vec::with_capacity(old.len().max(new.len()));
    let mut anchors_total = 0usize;
    patience_myers_recurse(
        old,
        0,
        old.len(),
        new,
        0,
        new.len(),
        config,
        &mut ops,
        &mut anchors_total,
    );
    (ops, anchors_total)
}

#[allow(clippy::too_many_arguments)]
fn patience_myers_recurse<K: Ord>(
    old: &[K],
    old_start: usize,
    old_end: usize,
    new: &[K],
    new_start: usize,
    new_end: usize,
    config: &SequenceDiffConfig,
    out: &mut Vec<RawEditOp>,
    anchors_total: &mut usize,
) {
    // Trim common prefix
    let mut os = old_start;
    let mut ns = new_start;
    while os < old_end && ns < new_end && old[os] == new[ns] {
        out.push(RawEditOp::Keep {
            old_idx: os,
            new_idx: ns,
        });
        os += 1;
        ns += 1;
    }

    // Trim common suffix
    let mut oe = old_end;
    let mut ne = new_end;
    let mut suffix_keeps: Vec<RawEditOp> = Vec::new();
    while oe > os && ne > ns && old[oe - 1] == new[ne - 1] {
        oe -= 1;
        ne -= 1;
        suffix_keeps.push(RawEditOp::Keep {
            old_idx: oe,
            new_idx: ne,
        });
    }
    suffix_keeps.reverse();

    if os == oe {
        for j in ns..ne {
            out.push(RawEditOp::Insert { new_idx: j });
        }
        out.extend(suffix_keeps);
        return;
    }
    if ns == ne {
        for i in os..oe {
            out.push(RawEditOp::Delete { old_idx: i });
        }
        out.extend(suffix_keeps);
        return;
    }

    if config.use_patience_anchors {
        let anchors = patience_unique_anchors(&old[os..oe], &new[ns..ne]);
        if !anchors.is_empty() {
            *anchors_total += anchors.len();
            let mut cur_o = os;
            let mut cur_n = ns;
            for (rel_o, rel_n) in anchors {
                let abs_o = os + rel_o;
                let abs_n = ns + rel_n;
                if cur_o < abs_o || cur_n < abs_n {
                    patience_myers_recurse(
                        old,
                        cur_o,
                        abs_o,
                        new,
                        cur_n,
                        abs_n,
                        config,
                        out,
                        anchors_total,
                    );
                }
                out.push(RawEditOp::Keep {
                    old_idx: abs_o,
                    new_idx: abs_n,
                });
                cur_o = abs_o + 1;
                cur_n = abs_n + 1;
            }
            if cur_o < oe || cur_n < ne {
                patience_myers_recurse(old, cur_o, oe, new, cur_n, ne, config, out, anchors_total);
            }
            out.extend(suffix_keeps);
            return;
        }
    }

    // No unique anchors remaining -> Myers O(ND)
    let myers = myers_diff(&old[os..oe], &new[ns..ne], config.max_myers_d);
    for op in myers {
        out.push(match op {
            RawEditOp::Keep { old_idx, new_idx } => RawEditOp::Keep {
                old_idx: os + old_idx,
                new_idx: ns + new_idx,
            },
            RawEditOp::Delete { old_idx } => RawEditOp::Delete {
                old_idx: os + old_idx,
            },
            RawEditOp::Insert { new_idx } => RawEditOp::Insert {
                new_idx: ns + new_idx,
            },
        });
    }
    out.extend(suffix_keeps);
}

/// Full structural sequence diff combining Patience + Myers with:
/// 1. Exact content-fingerprint move detection (`Delete(i)` + `Insert(j)` with identical key)
/// 2. Fuzzy similarity-scored move detection across non-adjacent positions
/// 3. In-place `Modify` pairing for adjacent Delete+Insert hunks
pub fn diff_sequences_with_moves<K, F>(
    old_keys: &[K],
    new_keys: &[K],
    config: &SequenceDiffConfig,
    mut similarity_fn: F,
) -> SeqDiffResult
where
    K: Ord,
    F: FnMut(usize, usize) -> f64,
{
    let (raw_ops, anchors_found) = patience_myers_raw(old_keys, new_keys, config);

    let mut lcs_len = 0usize;
    let mut raw_deletes: Vec<usize> = Vec::new();
    let mut raw_inserts: Vec<usize> = Vec::new();

    // Also capture contiguous Delete/Insert hunks for in-place Modify detection
    let mut hunks: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
    let mut cur_del: Vec<usize> = Vec::new();
    let mut cur_ins: Vec<usize> = Vec::new();

    for &op in &raw_ops {
        match op {
            RawEditOp::Keep { .. } => {
                if !cur_del.is_empty() || !cur_ins.is_empty() {
                    hunks.push((std::mem::take(&mut cur_del), std::mem::take(&mut cur_ins)));
                }
                lcs_len += 1;
            }
            RawEditOp::Delete { old_idx } => {
                raw_deletes.push(old_idx);
                cur_del.push(old_idx);
            }
            RawEditOp::Insert { new_idx } => {
                raw_inserts.push(new_idx);
                cur_ins.push(new_idx);
            }
        }
    }
    if !cur_del.is_empty() || !cur_ins.is_empty() {
        hunks.push((cur_del, cur_ins));
    }

    let mut matched_del: BTreeSet<usize> = BTreeSet::new();
    let mut matched_ins: BTreeSet<usize> = BTreeSet::new();
    let mut move_by_old: BTreeMap<usize, (usize, f64, bool)> = BTreeMap::new();
    let mut modify_by_old: BTreeMap<usize, (usize, f64)> = BTreeMap::new();

    // Phase 1: Exact moves (identical key in raw_deletes & raw_inserts)
    if config.detect_moves && !raw_deletes.is_empty() && !raw_inserts.is_empty() {
        let mut ins_by_key: BTreeMap<&K, Vec<usize>> = BTreeMap::new();
        for &j in &raw_inserts {
            ins_by_key.entry(&new_keys[j]).or_default().push(j);
        }
        for &i in &raw_deletes {
            if let Some(candidates) = ins_by_key.get_mut(&old_keys[i])
                && let Some(pos) = candidates.iter().position(|j| !matched_ins.contains(j))
            {
                let j = candidates.remove(pos);
                matched_del.insert(i);
                matched_ins.insert(j);
                move_by_old.insert(i, (j, 1.0, true));
            }
        }
    }

    // Phase 2: In-place Modify pairing within contiguous (del_hunk, ins_hunk) pairs
    for (del_hunk, ins_hunk) in &hunks {
        let avail_del: Vec<usize> = del_hunk
            .iter()
            .copied()
            .filter(|i| !matched_del.contains(i))
            .collect();
        let avail_ins: Vec<usize> = ins_hunk
            .iter()
            .copied()
            .filter(|j| !matched_ins.contains(j))
            .collect();
        if avail_del.is_empty() || avail_ins.is_empty() {
            continue;
        }

        // Greedy highest-similarity pairing inside this local hunk
        let mut pairs: Vec<(usize, usize, f64)> = Vec::new();
        for &i in &avail_del {
            for &j in &avail_ins {
                let sim = similarity_fn(i, j);
                if sim >= config.modify_similarity_threshold {
                    pairs.push((i, j, sim));
                }
            }
        }
        // Sort deterministically: highest similarity first, then lowest (i, j)
        pairs.sort_by(|a, b| {
            b.2.total_cmp(&a.2)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        for (i, j, sim) in pairs {
            if !matched_del.contains(&i) && !matched_ins.contains(&j) {
                matched_del.insert(i);
                matched_ins.insert(j);
                modify_by_old.insert(i, (j, sim));
            }
        }
    }

    // Phase 3: Fuzzy cross-hunk moves among remaining unmatched Deletes & Inserts
    if config.detect_moves {
        let rem_del: Vec<usize> = raw_deletes
            .iter()
            .copied()
            .filter(|i| !matched_del.contains(i))
            .collect();
        let rem_ins: Vec<usize> = raw_inserts
            .iter()
            .copied()
            .filter(|j| !matched_ins.contains(j))
            .collect();

        if !rem_del.is_empty() && !rem_ins.is_empty() {
            let mut candidates: Vec<(usize, usize, f64)> = Vec::new();
            for &i in &rem_del {
                for &j in &rem_ins {
                    let sim = similarity_fn(i, j);
                    if sim >= config.move_similarity_threshold {
                        candidates.push((i, j, sim));
                    }
                }
            }
            candidates.sort_by(|a, b| {
                b.2.total_cmp(&a.2)
                    .then_with(|| a.0.cmp(&b.0))
                    .then_with(|| a.1.cmp(&b.1))
            });
            for (i, j, sim) in candidates {
                if !matched_del.contains(&i) && !matched_ins.contains(&j) {
                    matched_del.insert(i);
                    matched_ins.insert(j);
                    move_by_old.insert(i, (j, sim, false));
                }
            }
        }
    }

    // Phase 4: Residual 1-to-1 same-hunk replacement pairing (e.g., complete rewrite of one
    // paragraph at the same position when no cross-hunk move matched either side).
    for (del_hunk, ins_hunk) in &hunks {
        let rem_del: Vec<usize> = del_hunk
            .iter()
            .copied()
            .filter(|i| !matched_del.contains(i))
            .collect();
        let rem_ins: Vec<usize> = ins_hunk
            .iter()
            .copied()
            .filter(|j| !matched_ins.contains(j))
            .collect();
        if rem_del.len() == 1 && rem_ins.len() == 1 {
            let i = rem_del[0];
            let j = rem_ins[0];
            let sim = similarity_fn(i, j);
            matched_del.insert(i);
            matched_ins.insert(j);
            modify_by_old.insert(i, (j, sim));
        }
    }

    // Assemble final ordered SeqEdit list
    let moves_detected = move_by_old.len();
    let modifies_paired = modify_by_old.len();
    let mut edits = Vec::with_capacity(raw_ops.len());

    for &op in &raw_ops {
        match op {
            RawEditOp::Keep { old_idx, new_idx } => {
                edits.push(SeqEdit::Keep { old_idx, new_idx });
            }
            RawEditOp::Delete { old_idx } => {
                if let Some(&(new_idx, similarity, exact)) = move_by_old.get(&old_idx) {
                    edits.push(SeqEdit::Move {
                        old_idx,
                        new_idx,
                        similarity,
                        exact,
                    });
                } else if let Some(&(new_idx, similarity)) = modify_by_old.get(&old_idx) {
                    edits.push(SeqEdit::Modify {
                        old_idx,
                        new_idx,
                        similarity,
                    });
                } else {
                    edits.push(SeqEdit::Delete { old_idx });
                }
            }
            RawEditOp::Insert { new_idx } => {
                if !matched_ins.contains(&new_idx) {
                    edits.push(SeqEdit::Insert { new_idx });
                }
            }
        }
    }

    SeqDiffResult {
        edits,
        lcs_len,
        anchors_found,
        moves_detected,
        modifies_paired,
    }
}

/// Convenience helper: diff two paragraph slices using Patience + Myers + move detection.
pub fn diff_paragraph_sequences(
    old: &[Paragraph],
    new: &[Paragraph],
    config: &SequenceDiffConfig,
) -> SeqDiffResult {
    let old_keys: Vec<ContentFingerprint> = old.iter().map(fingerprint_paragraph_content).collect();
    let new_keys: Vec<ContentFingerprint> = new.iter().map(fingerprint_paragraph_content).collect();
    diff_sequences_with_moves(&old_keys, &new_keys, config, |i, j| {
        paragraph_similarity(&old[i], &new[j])
    })
}

/// Convenience helper: diff two table row slices using Patience + Myers + move detection.
pub fn diff_table_row_sequences(
    old: &[TableRow],
    new: &[TableRow],
    config: &SequenceDiffConfig,
) -> SeqDiffResult {
    let old_keys: Vec<ContentFingerprint> = old.iter().map(fingerprint_table_row_content).collect();
    let new_keys: Vec<ContentFingerprint> = new.iter().map(fingerprint_table_row_content).collect();
    diff_sequences_with_moves(&old_keys, &new_keys, config, |i, j| {
        table_row_similarity(&old[i], &new[j])
    })
}

// ── Granular Run-Level Text & Formatting Diff ───────────────────────────────

/// A single sequential byte-offset text edit on a run's `String`.
///
/// Applying a sequence of [`TextSpanEdit`]s in order transforms `old` into `new`;
/// reversing the sequence and swapping `old_text` <-> `new_text` transforms `new` back into `old`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSpanEdit {
    /// Byte offset in the live working string at the moment this edit is applied.
    pub byte_offset: usize,
    pub old_text: String,
    pub new_text: String,
}

/// Compute sequential minimal [`TextSpanEdit`]s transforming `old` into `new` using
/// Patience + Myers over word tokens (or grapheme clusters).
pub fn diff_text_spans(old: &str, new: &str, config: &SequenceDiffConfig) -> Vec<TextSpanEdit> {
    if old == new {
        return Vec::new();
    }
    if old.is_empty() || new.is_empty() {
        return vec![TextSpanEdit {
            byte_offset: 0,
            old_text: old.to_string(),
            new_text: new.to_string(),
        }];
    }

    let old_toks = if config.word_level_text_diff {
        tokenize_words(old)
    } else {
        segment_graphemes(old)
    };
    let new_toks = if config.word_level_text_diff {
        tokenize_words(new)
    } else {
        segment_graphemes(new)
    };

    let old_keys: Vec<&str> = old_toks.iter().map(|t| t.text.as_str()).collect();
    let new_keys: Vec<&str> = new_toks.iter().map(|t| t.text.as_str()).collect();
    let (raw_ops, _) = patience_myers_raw(&old_keys, &new_keys, config);

    // Group adjacent Delete/Insert token runs into coalesced sequential TextSpanEdits
    // maintaining the live byte cursor in the working string!
    let mut edits: Vec<TextSpanEdit> = Vec::new();
    let mut live_byte_pos = 0usize;
    let mut pending_old = String::new();
    let mut pending_new = String::new();
    let mut pending_start: Option<usize> = None;

    for op in raw_ops {
        match op {
            RawEditOp::Keep { old_idx, .. } => {
                if let Some(start) = pending_start.take() {
                    let old_chunk = std::mem::take(&mut pending_old);
                    let new_chunk = std::mem::take(&mut pending_new);
                    live_byte_pos = start + new_chunk.len();
                    edits.push(TextSpanEdit {
                        byte_offset: start,
                        old_text: old_chunk,
                        new_text: new_chunk,
                    });
                }
                live_byte_pos += old_toks[old_idx].text.len();
            }
            RawEditOp::Delete { old_idx } => {
                if pending_start.is_none() {
                    pending_start = Some(live_byte_pos);
                }
                pending_old.push_str(&old_toks[old_idx].text);
            }
            RawEditOp::Insert { new_idx } => {
                if pending_start.is_none() {
                    pending_start = Some(live_byte_pos);
                }
                pending_new.push_str(&new_toks[new_idx].text);
            }
        }
    }

    if let Some(start) = pending_start {
        edits.push(TextSpanEdit {
            byte_offset: start,
            old_text: pending_old,
            new_text: pending_new,
        });
    }

    edits
}

/// Apply a sequence of [`TextSpanEdit`]s to `text`, returning `None` if an offset or pre-image mismatches.
pub fn apply_text_span_edits(text: &mut String, edits: &[TextSpanEdit]) -> bool {
    for e in edits {
        let Some(end) = e.byte_offset.checked_add(e.old_text.len()) else {
            return false;
        };
        if end > text.len() || !text.is_char_boundary(e.byte_offset) || !text.is_char_boundary(end)
        {
            return false;
        }
        if &text[e.byte_offset..end] != e.old_text.as_str() {
            return false;
        }
        text.replace_range(e.byte_offset..end, &e.new_text);
    }
    true
}

/// Invert a sequence of [`TextSpanEdit`]s so applying it restores the original string.
pub fn invert_text_span_edits(edits: &[TextSpanEdit]) -> Vec<TextSpanEdit> {
    edits
        .iter()
        .rev()
        .map(|e| TextSpanEdit {
            byte_offset: e.byte_offset,
            old_text: e.new_text.clone(),
            new_text: e.old_text.clone(),
        })
        .collect()
}

/// Summary of formatting-level differences between two resolved [`CharShape`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFormattingDiff {
    pub old_char_shape_id: u16,
    pub new_char_shape_id: u16,
    pub changed_fields: Vec<String>,
}

/// Compare two [`CharShape`] values and return the list of field names that differ.
pub fn diff_char_shape_field_names(old: &CharShape, new: &CharShape) -> Vec<String> {
    let mut changed = Vec::new();
    if old.font_ids != new.font_ids {
        changed.push("font_ids".to_string());
    }
    if old.base_size != new.base_size {
        changed.push("base_size".to_string());
    }
    if old.bold != new.bold {
        changed.push("bold".to_string());
    }
    if old.italic != new.italic {
        changed.push("italic".to_string());
    }
    if old.underline != new.underline {
        changed.push("underline".to_string());
    }
    if old.strikeout != new.strikeout {
        changed.push("strikeout".to_string());
    }
    if old.outline != new.outline {
        changed.push("outline".to_string());
    }
    if old.shadow != new.shadow {
        changed.push("shadow".to_string());
    }
    if old.emboss != new.emboss {
        changed.push("emboss".to_string());
    }
    if old.engrave != new.engrave {
        changed.push("engrave".to_string());
    }
    if old.superscript != new.superscript {
        changed.push("superscript".to_string());
    }
    if old.subscript != new.subscript {
        changed.push("subscript".to_string());
    }
    if old.text_color != new.text_color {
        changed.push("text_color".to_string());
    }
    if old.shade_color != new.shade_color {
        changed.push("shade_color".to_string());
    }
    if old.ratio_percent != new.ratio_percent {
        changed.push("ratio_percent".to_string());
    }
    if old.spacing_percent != new.spacing_percent {
        changed.push("spacing_percent".to_string());
    }
    if old.ratios != new.ratios {
        changed.push("ratios".to_string());
    }
    if old.spacings != new.spacings {
        changed.push("spacings".to_string());
    }
    if old.rel_sizes != new.rel_sizes {
        changed.push("rel_sizes".to_string());
    }
    if old.char_offsets != new.char_offsets {
        changed.push("char_offsets".to_string());
    }
    if old.underline_shape != new.underline_shape {
        changed.push("underline_shape".to_string());
    }
    if old.underline_color != new.underline_color {
        changed.push("underline_color".to_string());
    }
    if old.outline_type != new.outline_type {
        changed.push("outline_type".to_string());
    }
    if old.shadow_type != new.shadow_type {
        changed.push("shadow_type".to_string());
    }
    if old.shadow_offset_x != new.shadow_offset_x {
        changed.push("shadow_offset_x".to_string());
    }
    if old.shadow_offset_y != new.shadow_offset_y {
        changed.push("shadow_offset_y".to_string());
    }
    if old.shadow_color != new.shadow_color {
        changed.push("shadow_color".to_string());
    }
    if old.strikeout_shape != new.strikeout_shape {
        changed.push("strikeout_shape".to_string());
    }
    if old.strikeout_color != new.strikeout_color {
        changed.push("strikeout_color".to_string());
    }
    if old.overline_shape != new.overline_shape {
        changed.push("overline_shape".to_string());
    }
    if old.overline_color != new.overline_color {
        changed.push("overline_color".to_string());
    }
    if old.sym_mark != new.sym_mark {
        changed.push("sym_mark".to_string());
    }
    if old.use_font_space != new.use_font_space {
        changed.push("use_font_space".to_string());
    }
    if old.use_kerning != new.use_kerning {
        changed.push("use_kerning".to_string());
    }
    if old.border_fill_id != new.border_fill_id {
        changed.push("border_fill_id".to_string());
    }
    changed
}

/// Granular diff entry between two run sequences inside a paragraph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RunDiffOp {
    Keep {
        old_idx: usize,
        new_idx: usize,
    },
    Delete {
        old_idx: usize,
    },
    Insert {
        new_idx: usize,
    },
    Modify {
        old_idx: usize,
        new_idx: usize,
        text_edits: Vec<TextSpanEdit>,
        formatting: Option<RunFormattingDiff>,
        control_changed: bool,
    },
}

/// Align two run slices and extract granular text + formatting diffs for each modified run.
pub fn diff_run_sequences(
    old_runs: &[Run],
    new_runs: &[Run],
    old_doc_info: Option<&DocInfo>,
    new_doc_info: Option<&DocInfo>,
    config: &SequenceDiffConfig,
) -> Vec<RunDiffOp> {
    let old_keys: Vec<ContentFingerprint> = old_runs.iter().map(fingerprint_run_content).collect();
    let new_keys: Vec<ContentFingerprint> = new_runs.iter().map(fingerprint_run_content).collect();

    // Disable move detection at the run level so adjacent formatting/text edits pair cleanly
    let mut run_cfg = config.clone();
    run_cfg.detect_moves = false;
    run_cfg.modify_similarity_threshold = 0.20;

    let seq = diff_sequences_with_moves(&old_keys, &new_keys, &run_cfg, |i, j| {
        run_similarity(&old_runs[i], &new_runs[j])
    });

    let mut out = Vec::with_capacity(seq.edits.len());
    for edit in seq.edits {
        match edit {
            SeqEdit::Keep { old_idx, new_idx } => {
                let r_old = &old_runs[old_idx];
                let r_new = &new_runs[new_idx];
                if r_old.char_shape_id == r_new.char_shape_id
                    && fingerprint_run_exact(r_old) == fingerprint_run_exact(r_new)
                {
                    out.push(RunDiffOp::Keep { old_idx, new_idx });
                } else {
                    let formatting = compute_run_formatting_diff(
                        r_old.char_shape_id,
                        r_new.char_shape_id,
                        old_doc_info,
                        new_doc_info,
                    );
                    out.push(RunDiffOp::Modify {
                        old_idx,
                        new_idx,
                        text_edits: Vec::new(),
                        formatting,
                        control_changed: false,
                    });
                }
            }
            SeqEdit::Delete { old_idx } => out.push(RunDiffOp::Delete { old_idx }),
            SeqEdit::Insert { new_idx } => out.push(RunDiffOp::Insert { new_idx }),
            SeqEdit::Modify {
                old_idx, new_idx, ..
            }
            | SeqEdit::Move {
                old_idx, new_idx, ..
            } => {
                let r_old = &old_runs[old_idx];
                let r_new = &new_runs[new_idx];
                let text_edits = diff_text_spans(&r_old.text, &r_new.text, config);
                let formatting = compute_run_formatting_diff(
                    r_old.char_shape_id,
                    r_new.char_shape_id,
                    old_doc_info,
                    new_doc_info,
                );
                let control_changed = !inline_controls_equal(&r_old.control, &r_new.control);
                out.push(RunDiffOp::Modify {
                    old_idx,
                    new_idx,
                    text_edits,
                    formatting,
                    control_changed,
                });
            }
        }
    }
    out
}

fn compute_run_formatting_diff(
    old_cs_id: u16,
    new_cs_id: u16,
    old_doc_info: Option<&DocInfo>,
    new_doc_info: Option<&DocInfo>,
) -> Option<RunFormattingDiff> {
    if old_cs_id == new_cs_id {
        if let (Some(odi), Some(ndi)) = (old_doc_info, new_doc_info) {
            let cs_a = odi.char_shape(old_cs_id);
            let cs_b = ndi.char_shape(new_cs_id);
            let changed = diff_char_shape_field_names(&cs_a, &cs_b);
            if !changed.is_empty() {
                return Some(RunFormattingDiff {
                    old_char_shape_id: old_cs_id,
                    new_char_shape_id: new_cs_id,
                    changed_fields: changed,
                });
            }
        }
        return None;
    }
    let changed_fields = match (old_doc_info, new_doc_info) {
        (Some(odi), Some(ndi)) => {
            diff_char_shape_field_names(&odi.char_shape(old_cs_id), &ndi.char_shape(new_cs_id))
        }
        _ => vec!["char_shape_id".to_string()],
    };
    Some(RunFormattingDiff {
        old_char_shape_id: old_cs_id,
        new_char_shape_id: new_cs_id,
        changed_fields,
    })
}

fn run_similarity(a: &Run, b: &Run) -> f64 {
    match (&a.control, &b.control) {
        (None, None) => {
            let tsim = text_similarity(&a.text, &b.text);
            let style_bonus = if a.char_shape_id == b.char_shape_id {
                0.15
            } else {
                0.0
            };
            (tsim * 0.85 + style_bonus).min(1.0)
        }
        (Some(InlineControl::Table(_)), Some(InlineControl::Table(_))) => 0.90,
        (Some(InlineControl::Equation(ea)), Some(InlineControl::Equation(eb))) => {
            0.3 + 0.7 * text_similarity(&ea.script, &eb.script)
        }
        (Some(InlineControl::Field(fa)), Some(InlineControl::Field(fb))) => {
            if fa.kind == fb.kind && fa.name == fb.name {
                0.5 + 0.5 * text_similarity(&fa.text, &fb.text)
            } else {
                0.25
            }
        }
        (Some(_), Some(_)) => {
            if inline_controls_equal(&a.control, &b.control) {
                0.95
            } else {
                0.15
            }
        }
        _ => 0.0,
    }
}

fn inline_controls_equal(a: &Option<InlineControl>, b: &Option<InlineControl>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ca), Some(cb)) => {
            let mut ha = HashBuffer::with_capacity(64);
            let mut hb = HashBuffer::with_capacity(64);
            feed_inline_control(&mut ha, ca, true);
            feed_inline_control(&mut hb, cb, true);
            ha.buf == hb.buf
        }
        _ => false,
    }
}
