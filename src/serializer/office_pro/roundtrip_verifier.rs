//! Cross-Format Equivalence & Fidelity Verifier (`HWP5 ↔ HWPX ↔ HML ↔ DOCX ↔ ODT ↔ RTF`).
//!
//! Automated invariant suite comparing any two [`Document`] instances (or running live
//! single-format, chained, and full-matrix cross-format roundtrips) across seven semantic
//! fidelity dimensions:
//!
//! 1. **Text** preservation (normalized body + table text similarity)
//! 2. **Paragraph count** preservation (non-empty and total paragraph counts)
//! 3. **Table geometry & cells** (table count, row/col dimensions, merged spans, cell text)
//! 4. **Styles** (bold, italic, underline, strikeout, non-default colors, font sizes, alignments)
//! 5. **Footnotes** (and endnotes: count + note body text)
//! 6. **Hyperlinks** (count, target URL/command, display text)
//! 7. **Images** (embedded picture count, `BinData` SHA-256 byte preservation, dimensions)
//!
//! 100% clean-room, WASM-safe, and deterministic.

use crate::error::{Hwp2xError, Result};
use crate::interop::{export_docx, export_odt, export_rtf, parse_docx, parse_odt, parse_rtf};
use crate::model::{
    Alignment, Document, FieldKind, InlineControl, Paragraph, Table, UnderlineKind, sha256_digest,
};
use crate::parser::hml::parse_hml;
use crate::parser::hwp5::parse_hwp5;
use crate::parser::hwpx::parse_hwpx;
use crate::serializer::hml::serialize_hml;
use crate::serializer::hwp5::serialize_hwp5;
use crate::serializer::hwpx::serialize_hwpx;
use crate::serializer::office_pro::canonicalizer::canonical_document_hash;
use crate::serializer::office_pro::hwpx_schema::validate_hwpx_schema;
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Supported document formats in the cross-format roundtrip verification suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RoundtripFormat {
    Hwp5,
    Hwpx,
    Hml,
    Docx,
    Odt,
    Rtf,
}

impl RoundtripFormat {
    /// Complete ordered list of all six roundtrip-capable formats.
    pub const ALL: [RoundtripFormat; 6] = [
        RoundtripFormat::Hwp5,
        RoundtripFormat::Hwpx,
        RoundtripFormat::Hml,
        RoundtripFormat::Docx,
        RoundtripFormat::Odt,
        RoundtripFormat::Rtf,
    ];

    /// Human-readable short label for reporting.
    pub const fn label(&self) -> &'static str {
        match self {
            RoundtripFormat::Hwp5 => "HWP5",
            RoundtripFormat::Hwpx => "HWPX",
            RoundtripFormat::Hml => "HML",
            RoundtripFormat::Docx => "DOCX",
            RoundtripFormat::Odt => "ODT",
            RoundtripFormat::Rtf => "RTF",
        }
    }

    /// Serialize `doc` into this format's wire bytes.
    pub fn encode(&self, doc: &Document) -> Result<Vec<u8>> {
        match self {
            RoundtripFormat::Hwp5 => serialize_hwp5(doc),
            RoundtripFormat::Hwpx => serialize_hwpx(doc),
            RoundtripFormat::Hml => serialize_hml(doc, true).map(String::into_bytes),
            RoundtripFormat::Docx => export_docx(doc),
            RoundtripFormat::Odt => export_odt(doc),
            RoundtripFormat::Rtf => export_rtf(doc),
        }
    }

    /// Parse wire bytes in this format back into a canonical [`Document`].
    pub fn decode(&self, bytes: &[u8]) -> Result<Document> {
        match self {
            RoundtripFormat::Hwp5 => parse_hwp5(bytes),
            RoundtripFormat::Hwpx => parse_hwpx(bytes),
            RoundtripFormat::Hml => {
                let xml = std::str::from_utf8(bytes).map_err(|e| {
                    Hwp2xError::InvalidFormat(format!("HML output is not valid UTF-8: {e}"))
                })?;
                parse_hml(xml)
            }
            RoundtripFormat::Docx => parse_docx(bytes),
            RoundtripFormat::Odt => parse_odt(bytes),
            RoundtripFormat::Rtf => parse_rtf(bytes),
        }
    }
}

/// Score for a single fidelity invariant dimension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DimensionScore {
    /// Normalized score in `[0.0, 1.0]`.
    pub score: f64,
    /// Reference item count / metric.
    pub expected: usize,
    /// Candidate item count / metric.
    pub actual: usize,
    /// `true` when the reference document exercises this feature (or candidate spuriously added it).
    pub applicable: bool,
    /// Diagnostic details explaining any score deductions.
    pub notes: Vec<String>,
}

/// Relative weights for combining dimension scores into an overall equivalence score.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EquivalenceWeights {
    pub text: f64,
    pub paragraphs: f64,
    pub tables: f64,
    pub styles: f64,
    pub footnotes: f64,
    pub hyperlinks: f64,
    pub images: f64,
}

impl Default for EquivalenceWeights {
    fn default() -> Self {
        Self {
            text: 0.25,
            paragraphs: 0.10,
            tables: 0.20,
            styles: 0.15,
            footnotes: 0.10,
            hyperlinks: 0.10,
            images: 0.10,
        }
    }
}

/// Scored semantic equivalence report comparing a candidate [`Document`] against a reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EquivalenceReport {
    pub text: DimensionScore,
    pub paragraphs: DimensionScore,
    pub tables: DimensionScore,
    pub styles: DimensionScore,
    pub footnotes: DimensionScore,
    pub hyperlinks: DimensionScore,
    pub images: DimensionScore,
    /// Weighted normalized score in `[0.0, 1.0]` over applicable dimensions.
    pub overall_score: f64,
    /// Weighted percentage score in `[0.0, 100.0]`.
    pub overall_score_percent: f64,
    /// `true` when both documents share the exact same canonical SHA-256 hash.
    pub exact_canonical_match: bool,
}

impl EquivalenceReport {
    /// Returns `true` when `overall_score >= min_score`.
    pub fn passed(&self, min_score: f64) -> bool {
        self.overall_score >= min_score
    }
}

/// Outcome of roundtripping a [`Document`] through a single [`RoundtripFormat`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormatRoundtripResult {
    pub format: RoundtripFormat,
    pub encoded_bytes: usize,
    pub encode_ok: bool,
    pub decode_ok: bool,
    pub error: Option<String>,
    /// Set to `Some(report.valid)` when `format == RoundtripFormat::Hwpx`.
    pub hwpx_schema_valid: Option<bool>,
    pub equivalence: Option<EquivalenceReport>,
}

/// Single step in a multi-format conversion chain (`A -> B -> C -> ...`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChainStepResult {
    pub step_index: usize,
    pub from_format: String,
    pub to_format: RoundtripFormat,
    pub encoded_bytes: usize,
    pub equivalence_vs_origin: EquivalenceReport,
    pub equivalence_vs_prev: EquivalenceReport,
}

/// Complete report for a multi-hop cross-format conversion chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChainRoundtripReport {
    pub chain: Vec<RoundtripFormat>,
    pub steps: Vec<ChainStepResult>,
    pub final_equivalence: Option<EquivalenceReport>,
    pub error: Option<String>,
}

/// Matrix report running all six formats (`HWP5`, `HWPX`, `HML`, `DOCX`, `ODT`, `RTF`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossFormatMatrixReport {
    pub results: Vec<FormatRoundtripResult>,
    pub average_score: f64,
    pub min_score: f64,
    pub all_succeeded: bool,
}

impl CrossFormatMatrixReport {
    pub fn result_for(&self, format: RoundtripFormat) -> Option<&FormatRoundtripResult> {
        self.results.iter().find(|r| r.format == format)
    }
}

/// Compare `candidate` against `reference` using default [`EquivalenceWeights`].
pub fn compare_documents(reference: &Document, candidate: &Document) -> EquivalenceReport {
    compare_documents_with_weights(reference, candidate, &EquivalenceWeights::default())
}

/// Compare `candidate` against `reference` with explicit [`EquivalenceWeights`].
pub fn compare_documents_with_weights(
    reference: &Document,
    candidate: &Document,
    weights: &EquivalenceWeights,
) -> EquivalenceReport {
    let ref_feat = DocumentFeatures::extract(reference);
    let cand_feat = DocumentFeatures::extract(candidate);

    let text = score_text(&ref_feat, &cand_feat);
    let paragraphs = score_paragraphs(&ref_feat, &cand_feat);
    let tables = score_tables(&ref_feat, &cand_feat);
    let styles = score_styles(&ref_feat, &cand_feat);
    let footnotes = score_footnotes(&ref_feat, &cand_feat);
    let hyperlinks = score_hyperlinks(&ref_feat, &cand_feat);
    let images = score_images(&ref_feat, &cand_feat);

    let pairs = [
        (&text, weights.text),
        (&paragraphs, weights.paragraphs),
        (&tables, weights.tables),
        (&styles, weights.styles),
        (&footnotes, weights.footnotes),
        (&hyperlinks, weights.hyperlinks),
        (&images, weights.images),
    ];

    let mut weighted_sum = 0.0f64;
    let mut weight_total = 0.0f64;
    for (dim, w) in pairs {
        if dim.applicable && w > 0.0 {
            weighted_sum += dim.score.clamp(0.0, 1.0) * w;
            weight_total += w;
        }
    }
    let overall_score = if weight_total > 0.0 {
        (weighted_sum / weight_total).clamp(0.0, 1.0)
    } else {
        1.0
    };

    let exact_canonical_match =
        canonical_document_hash(reference) == canonical_document_hash(candidate);

    EquivalenceReport {
        text,
        paragraphs,
        tables,
        styles,
        footnotes,
        hyperlinks,
        images,
        overall_score,
        overall_score_percent: overall_score * 100.0,
        exact_canonical_match,
    }
}

/// Roundtrip `doc` through a single `format` (`encode -> decode`) and evaluate fidelity.
pub fn verify_single_format_roundtrip(
    doc: &Document,
    format: RoundtripFormat,
) -> FormatRoundtripResult {
    let encoded = match format.encode(doc) {
        Ok(bytes) => bytes,
        Err(e) => {
            return FormatRoundtripResult {
                format,
                encoded_bytes: 0,
                encode_ok: false,
                decode_ok: false,
                error: Some(format!("{} encode failed: {e}", format.label())),
                hwpx_schema_valid: None,
                equivalence: None,
            };
        }
    };

    let hwpx_schema_valid = if format == RoundtripFormat::Hwpx {
        Some(validate_hwpx_schema(&encoded).is_valid())
    } else {
        None
    };

    let decoded = match format.decode(&encoded) {
        Ok(d) => d,
        Err(e) => {
            return FormatRoundtripResult {
                format,
                encoded_bytes: encoded.len(),
                encode_ok: true,
                decode_ok: false,
                error: Some(format!("{} decode failed: {e}", format.label())),
                hwpx_schema_valid,
                equivalence: None,
            };
        }
    };

    let eq = compare_documents(doc, &decoded);
    FormatRoundtripResult {
        format,
        encoded_bytes: encoded.len(),
        encode_ok: true,
        decode_ok: true,
        error: None,
        hwpx_schema_valid,
        equivalence: Some(eq),
    }
}

/// Run a multi-hop cross-format conversion chain (`origin -> chain[0] -> chain[1] -> ...`).
pub fn verify_cross_format_chain(
    origin: &Document,
    chain: &[RoundtripFormat],
) -> ChainRoundtripReport {
    let mut current = origin.clone();
    let mut prev_label = "Origin".to_string();
    let mut steps = Vec::with_capacity(chain.len());

    for (idx, &fmt) in chain.iter().enumerate() {
        let bytes = match fmt.encode(&current) {
            Ok(b) => b,
            Err(e) => {
                return ChainRoundtripReport {
                    chain: chain.to_vec(),
                    steps,
                    final_equivalence: None,
                    error: Some(format!(
                        "Chain step {idx} ({prev_label} -> {}) encode failed: {e}",
                        fmt.label()
                    )),
                };
            }
        };
        let next_doc = match fmt.decode(&bytes) {
            Ok(d) => d,
            Err(e) => {
                return ChainRoundtripReport {
                    chain: chain.to_vec(),
                    steps,
                    final_equivalence: None,
                    error: Some(format!(
                        "Chain step {idx} ({prev_label} -> {}) decode failed: {e}",
                        fmt.label()
                    )),
                };
            }
        };

        let eq_origin = compare_documents(origin, &next_doc);
        let eq_prev = compare_documents(&current, &next_doc);
        steps.push(ChainStepResult {
            step_index: idx,
            from_format: prev_label,
            to_format: fmt,
            encoded_bytes: bytes.len(),
            equivalence_vs_origin: eq_origin,
            equivalence_vs_prev: eq_prev,
        });
        prev_label = fmt.label().to_string();
        current = next_doc;
    }

    let final_equivalence = steps.last().map(|s| s.equivalence_vs_origin.clone());
    ChainRoundtripReport {
        chain: chain.to_vec(),
        steps,
        final_equivalence,
        error: None,
    }
}

/// Verify `doc` across all six supported formats (`HWP5`, `HWPX`, `HML`, `DOCX`, `ODT`, `RTF`).
pub fn verify_all_formats_matrix(doc: &Document) -> CrossFormatMatrixReport {
    let results: Vec<FormatRoundtripResult> = RoundtripFormat::ALL
        .iter()
        .map(|&fmt| verify_single_format_roundtrip(doc, fmt))
        .collect();

    let all_succeeded = results.iter().all(|r| r.encode_ok && r.decode_ok);
    let mut sum = 0.0f64;
    let mut min_score = 1.0f64;
    for r in &results {
        let s = r
            .equivalence
            .as_ref()
            .map(|e| e.overall_score)
            .unwrap_or(0.0);
        sum += s;
        if s < min_score {
            min_score = s;
        }
    }
    let average_score = if results.is_empty() {
        1.0
    } else {
        sum / (results.len() as f64)
    };

    CrossFormatMatrixReport {
        results,
        average_score,
        min_score,
        all_succeeded,
    }
}

// ── Feature Extraction & Scoring ────────────────────────────────────────────

#[derive(Debug, Default)]
struct TableSignature {
    rows: u16,
    cols: u16,
    spans: Vec<(u16, u16, u16, u16)>,
    cell_texts: Vec<String>,
}

#[derive(Debug, Default)]
struct StyleSignature {
    bold_texts: Vec<String>,
    italic_texts: Vec<String>,
    underline_texts: Vec<String>,
    strikeout_texts: Vec<String>,
    colored_runs: BTreeSet<(u8, u8, u8)>,
    font_sizes_half_pt: BTreeSet<i32>,
    alignments: BTreeSet<u8>,
}

#[derive(Debug)]
struct FootnoteSignature {
    is_endnote: bool,
    text: String,
}

#[derive(Debug)]
struct HyperlinkSignature {
    url: String,
    text: String,
}

#[derive(Debug)]
struct ImageSignature {
    sha256: Option<[u8; 32]>,
    byte_len: usize,
    width: HwpUnit,
    height: HwpUnit,
}

#[derive(Debug, Default)]
struct DocumentFeatures {
    normalized_text: String,
    total_paragraphs: usize,
    non_empty_paragraphs: usize,
    tables: Vec<TableSignature>,
    styles: StyleSignature,
    footnotes: Vec<FootnoteSignature>,
    hyperlinks: Vec<HyperlinkSignature>,
    images: Vec<ImageSignature>,
}

impl DocumentFeatures {
    fn extract(doc: &Document) -> Self {
        let mut feat = Self::default();
        let mut text_parts: Vec<String> = Vec::new();

        for sec in &doc.sections {
            feat.total_paragraphs += sec.paragraphs.len();
            for para in &sec.paragraphs {
                let pt = extract_para_body_text(para);
                if !pt.is_empty() {
                    feat.non_empty_paragraphs += 1;
                    text_parts.push(pt);
                }
                feat.inspect_paragraph(doc, para);
            }
        }

        feat.normalized_text = normalize_ws(&text_parts.join(" "));
        feat
    }

    fn inspect_paragraph(&mut self, doc: &Document, para: &Paragraph) {
        let ps = doc.doc_info.para_shape(para.para_shape_id);
        let align_code = alignment_code(ps.alignment);
        if !matches!(ps.alignment, Alignment::Left | Alignment::Justify) {
            self.styles.alignments.insert(align_code);
        }

        for run in &para.runs {
            let cs = doc.doc_info.char_shape(run.char_shape_id);
            let run_text = normalize_ws(&run.text);
            if !run_text.is_empty() {
                if cs.bold {
                    self.styles.bold_texts.push(run_text.clone());
                }
                if cs.italic {
                    self.styles.italic_texts.push(run_text.clone());
                }
                if cs.underline != UnderlineKind::None {
                    self.styles.underline_texts.push(run_text.clone());
                }
                if cs.strikeout {
                    self.styles.strikeout_texts.push(run_text.clone());
                }
                if cs.text_color != ColorRef::BLACK {
                    self.styles.colored_runs.insert((
                        cs.text_color.r,
                        cs.text_color.g,
                        cs.text_color.b,
                    ));
                }
                // Quantize font size to nearest 0.5pt to absorb unit rounding across DOCX/RTF/ODT.
                let half_pt = (cs.base_size.to_pt() * 2.0).round() as i32;
                if half_pt > 0 && (half_pt - 20).abs() >= 2 {
                    self.styles.font_sizes_half_pt.insert(half_pt);
                }
            }

            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        self.tables.push(extract_table_sig(tbl));
                        for row in &tbl.rows {
                            for cell in &row.cells {
                                for cp in &cell.paragraphs {
                                    self.inspect_paragraph(doc, cp);
                                }
                            }
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        let fn_text = fn_obj
                            .paragraphs
                            .iter()
                            .map(extract_para_body_text)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        self.footnotes.push(FootnoteSignature {
                            is_endnote: fn_obj.is_endnote,
                            text: normalize_ws(&fn_text),
                        });
                    }
                    InlineControl::Field(field) if field.kind == FieldKind::Hyperlink => {
                        self.hyperlinks.push(HyperlinkSignature {
                            url: field.command.trim().to_string(),
                            text: normalize_ws(&field.text),
                        });
                    }
                    InlineControl::Picture(pic) => {
                        let bin = doc
                            .doc_info
                            .bin_data
                            .iter()
                            .find(|b| b.id == pic.bin_item_id)
                            .or_else(|| {
                                pic.bin_item_id
                                    .checked_sub(1)
                                    .and_then(|idx| doc.doc_info.bin_data.get(idx as usize))
                            });
                        let (sha, byte_len) = match bin {
                            Some(b) if !b.data.is_empty() => {
                                (Some(sha256_digest(&b.data)), b.data.len())
                            }
                            _ => (None, 0),
                        };
                        self.images.push(ImageSignature {
                            sha256: sha,
                            byte_len,
                            width: pic.width,
                            height: pic.height,
                        });
                    }
                    InlineControl::TextBox(tb) => {
                        for tp in &tb.paragraphs {
                            self.inspect_paragraph(doc, tp);
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for sp in &sh.paragraphs {
                            self.inspect_paragraph(doc, sp);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn extract_para_body_text(para: &Paragraph) -> String {
    let mut parts = Vec::new();
    for run in &para.runs {
        if !run.text.is_empty() {
            parts.push(run.text.clone());
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) => {
                    if !f.text.is_empty() {
                        parts.push(f.text.clone());
                    } else if !f.instruction.is_empty() {
                        parts.push(f.instruction.clone());
                    }
                }
                InlineControl::Table(tbl) => {
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            for cp in &cell.paragraphs {
                                let ct = extract_para_body_text(cp);
                                if !ct.is_empty() {
                                    parts.push(ct);
                                }
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for tp in &tb.paragraphs {
                        let tt = extract_para_body_text(tp);
                        if !tt.is_empty() {
                            parts.push(tt);
                        }
                    }
                }
                InlineControl::Shape(sh) => {
                    for sp in &sh.paragraphs {
                        let st = extract_para_body_text(sp);
                        if !st.is_empty() {
                            parts.push(st);
                        }
                    }
                }
                InlineControl::Equation(eq) => {
                    if !eq.script.is_empty() {
                        parts.push(eq.script.clone());
                    }
                }
                InlineControl::Tab | InlineControl::LineBreak => parts.push(" ".to_string()),
                _ => {}
            }
        }
    }
    normalize_ws(&parts.join(" "))
}

fn extract_table_sig(tbl: &Table) -> TableSignature {
    let rows = if tbl.row_count > 0 {
        tbl.row_count
    } else {
        tbl.rows.len() as u16
    };
    let cols = if tbl.col_count > 0 {
        tbl.col_count
    } else {
        tbl.rows
            .iter()
            .map(|r| r.cells.len() as u16)
            .max()
            .unwrap_or(0)
    };
    let mut spans = Vec::new();
    let mut cell_texts = Vec::new();
    for row in &tbl.rows {
        for cell in &row.cells {
            if cell.col_span > 1 || cell.row_span > 1 {
                spans.push((cell.row, cell.col, cell.row_span, cell.col_span));
            }
            let txt = cell
                .paragraphs
                .iter()
                .map(extract_para_body_text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            cell_texts.push(normalize_ws(&txt));
        }
    }
    TableSignature {
        rows,
        cols,
        spans,
        cell_texts,
    }
}

fn alignment_code(a: Alignment) -> u8 {
    match a {
        Alignment::Justify => 0,
        Alignment::Left => 1,
        Alignment::Right => 2,
        Alignment::Center => 3,
        Alignment::Distribute => 4,
        Alignment::DistributeSpace => 5,
    }
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn count_ratio(expected: usize, actual: usize) -> f64 {
    if expected == 0 && actual == 0 {
        1.0
    } else {
        let lo = expected.min(actual) as f64;
        let hi = expected.max(actual) as f64;
        lo / hi
    }
}

/// Deterministic character-bigram Dice similarity in `[0.0, 1.0]`.
fn text_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.len() == 1 || bc.len() == 1 {
        let set_a: BTreeSet<char> = ac.into_iter().collect();
        let set_b: BTreeSet<char> = bc.into_iter().collect();
        let inter = set_a.intersection(&set_b).count();
        return (2.0 * inter as f64) / ((set_a.len() + set_b.len()) as f64);
    }
    let mut map_a: BTreeMap<(char, char), usize> = BTreeMap::new();
    for pair in ac.windows(2) {
        *map_a.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut map_b: BTreeMap<(char, char), usize> = BTreeMap::new();
    for pair in bc.windows(2) {
        *map_b.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut intersection = 0usize;
    for (k, &ca) in &map_a {
        if let Some(&cb) = map_b.get(k) {
            intersection += ca.min(cb);
        }
    }
    let total = (ac.len() - 1) + (bc.len() - 1);
    (2.0 * intersection as f64) / (total as f64)
}

fn score_text(r: &DocumentFeatures, c: &DocumentFeatures) -> DimensionScore {
    let expected = r.normalized_text.chars().count();
    let actual = c.normalized_text.chars().count();
    let applicable = expected > 0 || actual > 0;
    let score = text_similarity(&r.normalized_text, &c.normalized_text);
    let mut notes = Vec::new();
    if (score - 1.0).abs() > f64::EPSILON {
        notes.push(format!(
            "normalized text similarity {:.1}% (ref={expected} chars, cand={actual} chars)",
            score * 100.0
        ));
    }
    DimensionScore {
        score,
        expected,
        actual,
        applicable,
        notes,
    }
}

fn score_paragraphs(r: &DocumentFeatures, c: &DocumentFeatures) -> DimensionScore {
    let expected = r.non_empty_paragraphs.max(1);
    let actual = c.non_empty_paragraphs;
    let applicable = r.non_empty_paragraphs > 0 || c.non_empty_paragraphs > 0;
    let score = if !applicable {
        1.0
    } else {
        count_ratio(r.non_empty_paragraphs, c.non_empty_paragraphs)
    };
    let mut notes = Vec::new();
    if r.non_empty_paragraphs != c.non_empty_paragraphs {
        notes.push(format!(
            "non-empty paragraph count ref={} vs cand={} (total ref={} vs cand={})",
            r.non_empty_paragraphs, c.non_empty_paragraphs, r.total_paragraphs, c.total_paragraphs
        ));
    }
    DimensionScore {
        score,
        expected: if applicable {
            r.non_empty_paragraphs
        } else {
            expected
        },
        actual,
        applicable,
        notes,
    }
}

fn score_tables(r: &DocumentFeatures, c: &DocumentFeatures) -> DimensionScore {
    let expected = r.tables.len();
    let actual = c.tables.len();
    let applicable = expected > 0 || actual > 0;
    if !applicable {
        return DimensionScore {
            score: 1.0,
            expected: 0,
            actual: 0,
            applicable: false,
            notes: Vec::new(),
        };
    }

    let mut notes = Vec::new();
    let count_score = count_ratio(expected, actual);
    let paired = expected.min(actual);
    if paired == 0 {
        notes.push(format!(
            "table count mismatch: ref={expected}, cand={actual}"
        ));
        return DimensionScore {
            score: 0.0,
            expected,
            actual,
            applicable: true,
            notes,
        };
    }

    let mut pair_sum = 0.0f64;
    for i in 0..paired {
        let rt = &r.tables[i];
        let ct = &c.tables[i];
        let dim_score = 0.5 * count_ratio(rt.rows as usize, ct.rows as usize)
            + 0.5 * count_ratio(rt.cols as usize, ct.cols as usize);

        let span_score = if rt.spans.is_empty() && ct.spans.is_empty() {
            1.0
        } else {
            let rset: BTreeSet<_> = rt.spans.iter().copied().collect();
            let cset: BTreeSet<_> = ct.spans.iter().copied().collect();
            let inter = rset.intersection(&cset).count();
            let union = rset.union(&cset).count().max(1);
            inter as f64 / union as f64
        };

        let r_cells = rt.cell_texts.join(" | ");
        let c_cells = ct.cell_texts.join(" | ");
        let cell_score = text_similarity(&r_cells, &c_cells);

        if rt.rows != ct.rows || rt.cols != ct.cols {
            notes.push(format!(
                "table[{i}] geometry ref={}x{} vs cand={}x{}",
                rt.rows, rt.cols, ct.rows, ct.cols
            ));
        }
        if span_score < 1.0 {
            notes.push(format!(
                "table[{i}] merged cell span overlap {:.1}%",
                span_score * 100.0
            ));
        }
        pair_sum += 0.40 * dim_score + 0.15 * span_score + 0.45 * cell_score;
    }

    let detail_score = pair_sum / (paired as f64);
    let score = (0.30 * count_score + 0.70 * detail_score).clamp(0.0, 1.0);
    DimensionScore {
        score,
        expected,
        actual,
        applicable: true,
        notes,
    }
}

fn score_styles(r: &DocumentFeatures, c: &DocumentFeatures) -> DimensionScore {
    let mut sub_scores: Vec<f64> = Vec::new();
    let mut notes = Vec::new();

    let mut check_text_style = |label: &str, rv: &[String], cv: &[String]| {
        if !rv.is_empty() {
            let r_joined = normalize_ws(&rv.join(" "));
            let c_joined = normalize_ws(&cv.join(" "));
            let s = text_similarity(&r_joined, &c_joined);
            if s < 0.99 {
                notes.push(format!(
                    "style '{label}' preservation {:.1}% (ref={} runs, cand={} runs)",
                    s * 100.0,
                    rv.len(),
                    cv.len()
                ));
            }
            sub_scores.push(s);
        }
    };

    check_text_style("bold", &r.styles.bold_texts, &c.styles.bold_texts);
    check_text_style("italic", &r.styles.italic_texts, &c.styles.italic_texts);
    check_text_style(
        "underline",
        &r.styles.underline_texts,
        &c.styles.underline_texts,
    );
    check_text_style(
        "strikeout",
        &r.styles.strikeout_texts,
        &c.styles.strikeout_texts,
    );

    if !r.styles.colored_runs.is_empty() {
        let matched = r
            .styles
            .colored_runs
            .iter()
            .filter(|(rr, rg, rb)| {
                c.styles.colored_runs.iter().any(|(cr, cg, cb)| {
                    rr.abs_diff(*cr) <= 2 && rg.abs_diff(*cg) <= 2 && rb.abs_diff(*cb) <= 2
                })
            })
            .count();
        let s = matched as f64 / r.styles.colored_runs.len() as f64;
        if s < 0.99 {
            notes.push(format!(
                "text colors preserved {matched}/{}",
                r.styles.colored_runs.len()
            ));
        }
        sub_scores.push(s);
    }

    if !r.styles.font_sizes_half_pt.is_empty() {
        let matched = r
            .styles
            .font_sizes_half_pt
            .iter()
            .filter(|&&sz| {
                c.styles
                    .font_sizes_half_pt
                    .iter()
                    .any(|&csz| (sz - csz).abs() <= 1)
            })
            .count();
        let s = matched as f64 / r.styles.font_sizes_half_pt.len() as f64;
        if s < 0.99 {
            notes.push(format!(
                "non-default font sizes preserved {matched}/{}",
                r.styles.font_sizes_half_pt.len()
            ));
        }
        sub_scores.push(s);
    }

    if !r.styles.alignments.is_empty() {
        let matched = r
            .styles
            .alignments
            .intersection(&c.styles.alignments)
            .count();
        let s = matched as f64 / r.styles.alignments.len() as f64;
        if s < 0.99 {
            notes.push(format!(
                "paragraph alignments preserved {matched}/{}",
                r.styles.alignments.len()
            ));
        }
        sub_scores.push(s);
    }

    let expected = sub_scores.len();
    let applicable = expected > 0;
    let score = if applicable {
        sub_scores.iter().sum::<f64>() / (expected as f64)
    } else {
        1.0
    };
    let actual = sub_scores.iter().filter(|&&s| s >= 0.8).count();

    DimensionScore {
        score,
        expected,
        actual,
        applicable,
        notes,
    }
}

fn score_footnotes(r: &DocumentFeatures, c: &DocumentFeatures) -> DimensionScore {
    let expected = r.footnotes.len();
    let actual = c.footnotes.len();
    let applicable = expected > 0 || actual > 0;
    if !applicable {
        return DimensionScore {
            score: 1.0,
            expected: 0,
            actual: 0,
            applicable: false,
            notes: Vec::new(),
        };
    }

    let count_score = count_ratio(expected, actual);
    let paired = expected.min(actual);
    let mut notes = Vec::new();
    if paired == 0 {
        notes.push(format!(
            "footnote count mismatch: ref={expected}, cand={actual}"
        ));
        return DimensionScore {
            score: 0.0,
            expected,
            actual,
            applicable: true,
            notes,
        };
    }

    let mut text_sum = 0.0f64;
    for i in 0..paired {
        let sim = text_similarity(&r.footnotes[i].text, &c.footnotes[i].text);
        let kind_bonus = if r.footnotes[i].is_endnote == c.footnotes[i].is_endnote {
            1.0
        } else {
            0.8
        };
        text_sum += sim * kind_bonus;
        if sim < 0.95 {
            notes.push(format!("footnote[{i}] text similarity {:.1}%", sim * 100.0));
        }
    }
    let detail = text_sum / (paired as f64);
    let score = (0.35 * count_score + 0.65 * detail).clamp(0.0, 1.0);
    DimensionScore {
        score,
        expected,
        actual,
        applicable: true,
        notes,
    }
}

fn score_hyperlinks(r: &DocumentFeatures, c: &DocumentFeatures) -> DimensionScore {
    let expected = r.hyperlinks.len();
    let actual = c.hyperlinks.len();
    let applicable = expected > 0 || actual > 0;
    if !applicable {
        return DimensionScore {
            score: 1.0,
            expected: 0,
            actual: 0,
            applicable: false,
            notes: Vec::new(),
        };
    }

    let count_score = count_ratio(expected, actual);
    let paired = expected.min(actual);
    let mut notes = Vec::new();
    if paired == 0 {
        notes.push(format!(
            "hyperlink count mismatch: ref={expected}, cand={actual}"
        ));
        return DimensionScore {
            score: 0.0,
            expected,
            actual,
            applicable: true,
            notes,
        };
    }

    let mut matched_sum = 0.0f64;
    for rh in &r.hyperlinks {
        let best = c
            .hyperlinks
            .iter()
            .map(|ch| {
                let url_score = if !rh.url.is_empty() && rh.url == ch.url {
                    1.0
                } else {
                    text_similarity(&rh.url, &ch.url)
                };
                let label_score = if rh.text.is_empty() && ch.text.is_empty() {
                    1.0
                } else {
                    text_similarity(&rh.text, &ch.text)
                };
                0.70 * url_score + 0.30 * label_score
            })
            .fold(0.0f64, f64::max);
        if best < 0.95 {
            notes.push(format!("hyperlink '{}' match {:.1}%", rh.url, best * 100.0));
        }
        matched_sum += best;
    }

    let detail = matched_sum / (expected.max(1) as f64);
    let score = (0.30 * count_score + 0.70 * detail).clamp(0.0, 1.0);
    DimensionScore {
        score,
        expected,
        actual,
        applicable: true,
        notes,
    }
}

fn score_images(r: &DocumentFeatures, c: &DocumentFeatures) -> DimensionScore {
    let expected = r.images.len();
    let actual = c.images.len();
    let applicable = expected > 0 || actual > 0;
    if !applicable {
        return DimensionScore {
            score: 1.0,
            expected: 0,
            actual: 0,
            applicable: false,
            notes: Vec::new(),
        };
    }

    let count_score = count_ratio(expected, actual);
    let paired = expected.min(actual);
    let mut notes = Vec::new();
    if paired == 0 {
        notes.push(format!(
            "image count mismatch: ref={expected}, cand={actual}"
        ));
        return DimensionScore {
            score: 0.0,
            expected,
            actual,
            applicable: true,
            notes,
        };
    }

    let cand_hashes: BTreeSet<[u8; 32]> = c.images.iter().filter_map(|i| i.sha256).collect();
    let mut pair_sum = 0.0f64;
    for (i, ri) in r.images.iter().enumerate() {
        let payload_score = match ri.sha256 {
            Some(h) if cand_hashes.contains(&h) => 1.0,
            Some(_) => {
                if c.images.get(i).is_some_and(|ci| ci.byte_len > 0) {
                    0.5
                } else {
                    0.0
                }
            }
            None => 1.0,
        };
        let dim_score = if let Some(ci) = c.images.get(i) {
            let wr = dim_closeness(ri.width.raw(), ci.width.raw());
            let hr = dim_closeness(ri.height.raw(), ci.height.raw());
            0.5 * (wr + hr)
        } else {
            0.0
        };
        if payload_score < 1.0 {
            notes.push(format!(
                "image[{i}] payload SHA-256 mismatch (score={:.1}%)",
                payload_score * 100.0
            ));
        }
        pair_sum += 0.75 * payload_score + 0.25 * dim_score;
    }

    let detail = pair_sum / (expected.max(1) as f64);
    let score = (0.30 * count_score + 0.70 * detail).clamp(0.0, 1.0);
    DimensionScore {
        score,
        expected,
        actual,
        applicable: true,
        notes,
    }
}

fn dim_closeness(a: i32, b: i32) -> f64 {
    if a <= 0 && b <= 0 {
        return 1.0;
    }
    if a <= 0 || b <= 0 {
        return 0.0;
    }
    let lo = a.min(b) as f64;
    let hi = a.max(b) as f64;
    lo / hi
}
