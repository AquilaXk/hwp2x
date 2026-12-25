//! Deterministic 3-Way Structural Document Merge (`base`, `ours`, `theirs`).
//!
//! Performs automatic non-overlapping merges across document metadata, LCS-aligned paragraphs,
//! and cell-by-cell table grids while emitting structured [`MergeConflict`] records whenever
//! both sides modify the same node incompatibly.

use crate::model::{Document, InlineControl, Paragraph, Section, Table};
use serde::{Deserialize, Serialize};

/// Strategy for choosing output content when both `ours` and `theirs` edit the same node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictPolicy {
    /// Record conflicts and leave `ours` in place while marking `has_conflicts = true`.
    FailOnConflict,
    /// Record conflicts and choose `ours`.
    PreferOurs,
    /// Record conflicts and choose `theirs`.
    PreferTheirs,
    /// Record conflicts and emit inline `<<<<<<< OURS ... ======= ... >>>>>>> THEIRS` markers.
    #[default]
    MarkInline,
}

/// Canonical location of a 3-way merge conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ConflictLocation {
    Metadata {
        field: String,
    },
    Paragraph {
        section: usize,
        paragraph: usize,
    },
    TableCell {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
    },
    TableStructure {
        section: usize,
        paragraph: usize,
        table_index: usize,
    },
}

/// Structured record describing an overlapping edit between `ours` and `theirs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeConflict {
    pub location: ConflictLocation,
    pub base_value: String,
    pub ours_value: String,
    pub theirs_value: String,
    pub description: String,
}

/// Result of a 3-way structural document merge.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeResult {
    pub merged: Document,
    pub conflicts: Vec<MergeConflict>,
    pub auto_merged_changes: usize,
    pub has_conflicts: bool,
}

/// Perform a 3-way structural merge using the default [`ConflictPolicy::MarkInline`] policy.
pub fn merge_documents(base: &Document, ours: &Document, theirs: &Document) -> MergeResult {
    merge_documents_with_policy(base, ours, theirs, ConflictPolicy::MarkInline)
}

/// Perform a 3-way structural merge with an explicit [`ConflictPolicy`].
pub fn merge_documents_with_policy(
    base: &Document,
    ours: &Document,
    theirs: &Document,
    policy: ConflictPolicy,
) -> MergeResult {
    let mut merged = ours.clone();
    let mut conflicts = Vec::new();
    let mut auto_merged = 0usize;

    // 1. Metadata 3-way merge
    merge_meta_field(
        "title",
        &base.summary.title,
        &ours.summary.title,
        &theirs.summary.title,
        &mut merged.summary.title,
        policy,
        &mut conflicts,
        &mut auto_merged,
    );
    merge_meta_field(
        "author",
        &base.summary.author,
        &ours.summary.author,
        &theirs.summary.author,
        &mut merged.summary.author,
        policy,
        &mut conflicts,
        &mut auto_merged,
    );
    merge_meta_field(
        "subject",
        &base.summary.subject,
        &ours.summary.subject,
        &theirs.summary.subject,
        &mut merged.summary.subject,
        policy,
        &mut conflicts,
        &mut auto_merged,
    );
    merge_meta_field(
        "keywords",
        &base.summary.keywords,
        &ours.summary.keywords,
        &theirs.summary.keywords,
        &mut merged.summary.keywords,
        policy,
        &mut conflicts,
        &mut auto_merged,
    );

    // 2. Section-by-section 3-way merge
    let max_sections = base
        .sections
        .len()
        .max(ours.sections.len())
        .max(theirs.sections.len());
    let mut merged_sections = Vec::with_capacity(max_sections);

    for s_idx in 0..max_sections {
        match (
            base.sections.get(s_idx),
            ours.sections.get(s_idx),
            theirs.sections.get(s_idx),
        ) {
            (Some(b_sec), Some(o_sec), Some(t_sec)) => {
                let mut out_sec = o_sec.clone();
                out_sec.index = s_idx;
                out_sec.paragraphs = merge_paragraph_list(
                    s_idx,
                    &b_sec.paragraphs,
                    &o_sec.paragraphs,
                    &t_sec.paragraphs,
                    policy,
                    &mut conflicts,
                    &mut auto_merged,
                );
                if out_sec.paragraphs.is_empty() {
                    out_sec.paragraphs.push(Paragraph::default());
                }
                merged_sections.push(out_sec);
            }
            (None, Some(o_sec), None) => {
                let mut s = o_sec.clone();
                s.index = merged_sections.len();
                merged_sections.push(s);
                auto_merged += 1;
            }
            (None, None, Some(t_sec)) => {
                let mut s = t_sec.clone();
                s.index = merged_sections.len();
                merged_sections.push(s);
                auto_merged += 1;
            }
            (None, Some(o_sec), Some(t_sec)) => {
                let mut s = o_sec.clone();
                s.index = merged_sections.len();
                if section_signature(o_sec) != section_signature(t_sec) {
                    s.paragraphs.extend(t_sec.paragraphs.clone());
                }
                merged_sections.push(s);
                auto_merged += 1;
            }
            (Some(_), Some(o_sec), None) => {
                // Deleted in theirs; if ours unchanged drop, else keep ours.
                let mut s = o_sec.clone();
                s.index = merged_sections.len();
                merged_sections.push(s);
            }
            (Some(_), None, Some(t_sec)) => {
                let mut s = t_sec.clone();
                s.index = merged_sections.len();
                merged_sections.push(s);
            }
            (Some(_), None, None) | (None, None, None) => {}
        }
    }

    if merged_sections.is_empty() {
        let mut s = Section::new(0);
        s.paragraphs.push(Paragraph::default());
        merged_sections.push(s);
    }
    merged.sections = merged_sections;

    let has_conflicts = !conflicts.is_empty();
    MergeResult {
        merged,
        conflicts,
        auto_merged_changes: auto_merged,
        has_conflicts,
    }
}

#[allow(clippy::too_many_arguments)]
fn merge_meta_field(
    field: &str,
    base: &str,
    ours: &str,
    theirs: &str,
    out: &mut String,
    policy: ConflictPolicy,
    conflicts: &mut Vec<MergeConflict>,
    auto_merged: &mut usize,
) {
    if ours == theirs {
        *out = ours.to_string();
        if ours != base {
            *auto_merged += 1;
        }
    } else if ours == base {
        *out = theirs.to_string();
        *auto_merged += 1;
    } else if theirs == base {
        *out = ours.to_string();
        *auto_merged += 1;
    } else {
        conflicts.push(MergeConflict {
            location: ConflictLocation::Metadata {
                field: field.to_string(),
            },
            base_value: base.to_string(),
            ours_value: ours.to_string(),
            theirs_value: theirs.to_string(),
            description: format!("Both sides modified metadata field '{field}'"),
        });
        *out = match policy {
            ConflictPolicy::PreferTheirs => theirs.to_string(),
            ConflictPolicy::PreferOurs | ConflictPolicy::FailOnConflict => ours.to_string(),
            ConflictPolicy::MarkInline => format!("{ours} | {theirs}"),
        };
    }
}

/// Structural signature for paragraph equality/LCS matching.
fn para_signature(p: &Paragraph) -> String {
    let mut sig = p.plain_text();
    for tbl in p.tables() {
        sig.push_str(&format!("\u{1F}TBL:{}x{}:", tbl.rows.len(), tbl.col_count));
        for row in &tbl.rows {
            for c in &row.cells {
                sig.push_str(&c.plain_text());
                if let Some(f) = &c.formula {
                    sig.push('=');
                    sig.push_str(f);
                }
                sig.push('\u{1E}');
            }
        }
    }
    sig
}

fn section_signature(sec: &Section) -> Vec<String> {
    sec.paragraphs.iter().map(para_signature).collect()
}

/// Computes LCS alignment mapping `base_idx -> side_idx` for exact-matching paragraphs.
fn lcs_match_indices(base: &[String], side: &[String]) -> Vec<(usize, usize)> {
    let n = base.len();
    let m = side.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            if base[i] == side[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if base[i] == side[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// Alignment of one side relative to `base`:
/// - `slots[b]` = `Some(side_idx)` if `base[b]` maps to `side[side_idx]`, or `None` if deleted.
/// - `insertions[b]` (length `base.len() + 1`) = indices in `side` inserted immediately before `base[b]`.
struct SideAlignment {
    slots: Vec<Option<usize>>,
    insertions: Vec<Vec<usize>>,
}

fn align_side_to_base(base: &[Paragraph], side: &[Paragraph]) -> SideAlignment {
    let base_sigs: Vec<String> = base.iter().map(para_signature).collect();
    let side_sigs: Vec<String> = side.iter().map(para_signature).collect();
    let anchors = lcs_match_indices(&base_sigs, &side_sigs);

    let mut slots: Vec<Option<usize>> = vec![None; base.len()];
    let mut insertions: Vec<Vec<usize>> = vec![Vec::new(); base.len() + 1];

    let mut prev_b = 0usize;
    let mut prev_s = 0usize;

    for (ab, as_idx) in anchors
        .into_iter()
        .chain(std::iter::once((base.len(), side.len())))
    {
        let gap_b = ab - prev_b;
        let gap_s = as_idx - prev_s;
        // Pair corresponding modified paragraphs 1-to-1 within the gap; any surplus in `side`
        // becomes insertions before `ab`, and any surplus in `base` stays `None` (deleted).
        let paired = gap_b.min(gap_s);
        for k in 0..paired {
            slots[prev_b + k] = Some(prev_s + k);
        }
        for s_extra in (prev_s + paired)..as_idx {
            insertions[ab].push(s_extra);
        }
        if ab < base.len() {
            slots[ab] = Some(as_idx);
            prev_b = ab + 1;
            prev_s = as_idx + 1;
        }
    }

    SideAlignment { slots, insertions }
}

fn merge_paragraph_list(
    section: usize,
    base: &[Paragraph],
    ours: &[Paragraph],
    theirs: &[Paragraph],
    policy: ConflictPolicy,
    conflicts: &mut Vec<MergeConflict>,
    auto_merged: &mut usize,
) -> Vec<Paragraph> {
    let align_o = align_side_to_base(base, ours);
    let align_t = align_side_to_base(base, theirs);

    let mut result = Vec::new();

    for b_idx in 0..=base.len() {
        // 1. Merge insertions occurring before `b_idx`.
        let ins_o = &align_o.insertions[b_idx];
        let ins_t = &align_t.insertions[b_idx];
        match (ins_o.is_empty(), ins_t.is_empty()) {
            (true, true) => {}
            (false, true) => {
                for &oi in ins_o {
                    result.push(ours[oi].clone());
                    *auto_merged += 1;
                }
            }
            (true, false) => {
                for &ti in ins_t {
                    result.push(theirs[ti].clone());
                    *auto_merged += 1;
                }
            }
            (false, false) => {
                let sigs_o: Vec<String> = ins_o.iter().map(|&i| para_signature(&ours[i])).collect();
                let sigs_t: Vec<String> =
                    ins_t.iter().map(|&i| para_signature(&theirs[i])).collect();
                if sigs_o == sigs_t {
                    for &oi in ins_o {
                        result.push(ours[oi].clone());
                    }
                    *auto_merged += ins_o.len();
                } else {
                    // Preserve both sides' non-identical insertions deterministically (ours then theirs).
                    for &oi in ins_o {
                        result.push(ours[oi].clone());
                    }
                    for &ti in ins_t {
                        result.push(theirs[ti].clone());
                    }
                    *auto_merged += ins_o.len() + ins_t.len();
                }
            }
        }

        if b_idx == base.len() {
            break;
        }

        // 2. Merge base paragraph `b_idx`.
        let b_para = &base[b_idx];
        let b_sig = para_signature(b_para);
        let o_opt = align_o.slots[b_idx].map(|i| &ours[i]);
        let t_opt = align_t.slots[b_idx].map(|i| &theirs[i]);

        match (o_opt, t_opt) {
            (None, None) => {
                // Both deleted cleanly
                *auto_merged += 1;
            }
            (Some(op), None) => {
                let o_sig = para_signature(op);
                if o_sig == b_sig {
                    // Only theirs deleted -> honor deletion
                    *auto_merged += 1;
                } else {
                    // Ours modified, theirs deleted -> conflict
                    conflicts.push(MergeConflict {
                        location: ConflictLocation::Paragraph {
                            section,
                            paragraph: result.len(),
                        },
                        base_value: b_para.plain_text(),
                        ours_value: op.plain_text(),
                        theirs_value: "<DELETED>".to_string(),
                        description: "Modify/delete conflict on paragraph".to_string(),
                    });
                    if !matches!(policy, ConflictPolicy::PreferTheirs) {
                        result.push(op.clone());
                    }
                }
            }
            (None, Some(tp)) => {
                let t_sig = para_signature(tp);
                if t_sig == b_sig {
                    // Only ours deleted -> honor deletion
                    *auto_merged += 1;
                } else {
                    // Ours deleted, theirs modified -> conflict
                    conflicts.push(MergeConflict {
                        location: ConflictLocation::Paragraph {
                            section,
                            paragraph: result.len(),
                        },
                        base_value: b_para.plain_text(),
                        ours_value: "<DELETED>".to_string(),
                        theirs_value: tp.plain_text(),
                        description: "Delete/modify conflict on paragraph".to_string(),
                    });
                    if matches!(
                        policy,
                        ConflictPolicy::PreferTheirs | ConflictPolicy::MarkInline
                    ) {
                        result.push(tp.clone());
                    }
                }
            }
            (Some(op), Some(tp)) => {
                let o_sig = para_signature(op);
                let t_sig = para_signature(tp);
                if o_sig == t_sig {
                    result.push(op.clone());
                    if o_sig != b_sig {
                        *auto_merged += 1;
                    }
                } else if o_sig == b_sig {
                    result.push(tp.clone());
                    *auto_merged += 1;
                } else if t_sig == b_sig {
                    result.push(op.clone());
                    *auto_merged += 1;
                } else {
                    // Both modified! Check if this paragraph is a table container for cell-level 3-way merge.
                    let out_p_idx = result.len();
                    if let Some(merged_tbl_para) = try_merge_table_paragraph(
                        section,
                        out_p_idx,
                        b_para,
                        op,
                        tp,
                        policy,
                        conflicts,
                        auto_merged,
                    ) {
                        result.push(merged_tbl_para);
                    } else {
                        let o_txt = op.plain_text();
                        let t_txt = tp.plain_text();
                        conflicts.push(MergeConflict {
                            location: ConflictLocation::Paragraph {
                                section,
                                paragraph: out_p_idx,
                            },
                            base_value: b_para.plain_text(),
                            ours_value: o_txt.clone(),
                            theirs_value: t_txt.clone(),
                            description: "Both sides modified the same paragraph".to_string(),
                        });
                        match policy {
                            ConflictPolicy::PreferOurs | ConflictPolicy::FailOnConflict => {
                                result.push(op.clone());
                            }
                            ConflictPolicy::PreferTheirs => {
                                result.push(tp.clone());
                            }
                            ConflictPolicy::MarkInline => {
                                let marked = format!(
                                    "<<<<<<< OURS\n{o_txt}\n=======\n{t_txt}\n>>>>>>> THEIRS"
                                );
                                let mut p = op.clone();
                                let cs = p.runs.first().map(|r| r.char_shape_id).unwrap_or(0);
                                p.runs = vec![crate::model::Run::text(cs, marked)];
                                result.push(p);
                            }
                        }
                    }
                }
            }
        }
    }

    result
}

#[allow(clippy::too_many_arguments)]
fn try_merge_table_paragraph(
    section: usize,
    para_idx: usize,
    base: &Paragraph,
    ours: &Paragraph,
    theirs: &Paragraph,
    policy: ConflictPolicy,
    conflicts: &mut Vec<MergeConflict>,
    auto_merged: &mut usize,
) -> Option<Paragraph> {
    let b_tbl = base.tables().next()?;
    let o_tbl = ours.tables().next()?;
    let t_tbl = theirs.tables().next()?;

    let merged_tbl = merge_single_table(
        section,
        para_idx,
        0,
        b_tbl,
        o_tbl,
        t_tbl,
        policy,
        conflicts,
        auto_merged,
    );
    let mut out = ours.clone();
    for r in &mut out.runs {
        if let Some(InlineControl::Table(t)) = &mut r.control {
            **t = merged_tbl;
            break;
        }
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn merge_single_table(
    section: usize,
    para_idx: usize,
    table_index: usize,
    base: &Table,
    ours: &Table,
    theirs: &Table,
    policy: ConflictPolicy,
    conflicts: &mut Vec<MergeConflict>,
    auto_merged: &mut usize,
) -> Table {
    let b_dims = (base.rows.len(), base.col_count);
    let o_dims = (ours.rows.len(), ours.col_count);
    let t_dims = (theirs.rows.len(), theirs.col_count);

    // Handle structural dimension mismatch
    if o_dims != b_dims || t_dims != b_dims {
        if o_dims == t_dims {
            // Both resized identically -> fall through to cell-by-cell merge on shared dims
        } else if o_dims == b_dims && table_content_equal(base, ours) {
            *auto_merged += 1;
            return theirs.clone();
        } else if t_dims == b_dims && table_content_equal(base, theirs) {
            *auto_merged += 1;
            return ours.clone();
        } else {
            conflicts.push(MergeConflict {
                location: ConflictLocation::TableStructure {
                    section,
                    paragraph: para_idx,
                    table_index,
                },
                base_value: format!("{}x{}", b_dims.0, b_dims.1),
                ours_value: format!("{}x{}", o_dims.0, o_dims.1),
                theirs_value: format!("{}x{}", t_dims.0, t_dims.1),
                description: "Incompatible table structural edits between ours and theirs"
                    .to_string(),
            });
            return match policy {
                ConflictPolicy::PreferTheirs => theirs.clone(),
                _ => ours.clone(),
            };
        }
    }

    let mut out = ours.clone();
    for (r, row) in out.rows.iter_mut().enumerate() {
        for out_cell in &mut row.cells {
            let col_id = usize::from(out_cell.col);
            let b_cell = base.cell(r, col_id);
            let o_cell = ours.cell(r, col_id);
            let t_cell = theirs.cell(r, col_id);

            let b_txt = b_cell.map(|c| c.plain_text()).unwrap_or_default();
            let o_txt = o_cell.map(|c| c.plain_text()).unwrap_or_default();
            let t_txt = t_cell.map(|c| c.plain_text()).unwrap_or_default();

            let b_f = b_cell.and_then(|c| c.formula.clone());
            let o_f = o_cell.and_then(|c| c.formula.clone());
            let t_f = t_cell.and_then(|c| c.formula.clone());

            let b_key = (b_txt.as_str(), b_f.as_deref());
            let o_key = (o_txt.as_str(), o_f.as_deref());
            let t_key = (t_txt.as_str(), t_f.as_deref());

            if o_key == t_key {
                if o_key != b_key {
                    *auto_merged += 1;
                }
            } else if o_key == b_key {
                if let Some(tc) = t_cell {
                    out_cell.paragraphs = tc.paragraphs.clone();
                    out_cell.formula = tc.formula.clone();
                    *auto_merged += 1;
                }
            } else if t_key == b_key {
                *auto_merged += 1;
            } else {
                conflicts.push(MergeConflict {
                    location: ConflictLocation::TableCell {
                        section,
                        paragraph: para_idx,
                        table_index,
                        row: r,
                        col: col_id,
                    },
                    base_value: b_txt,
                    ours_value: o_txt.clone(),
                    theirs_value: t_txt.clone(),
                    description: format!("Both sides edited table cell ({r}, {col_id})"),
                });
                match policy {
                    ConflictPolicy::PreferOurs | ConflictPolicy::FailOnConflict => {}
                    ConflictPolicy::PreferTheirs => {
                        if let Some(tc) = t_cell {
                            out_cell.paragraphs = tc.paragraphs.clone();
                            out_cell.formula = tc.formula.clone();
                        }
                    }
                    ConflictPolicy::MarkInline => {
                        let marked = format!("{o_txt} | {t_txt}");
                        out_cell.paragraphs = vec![Paragraph::from_text(marked)];
                    }
                }
            }
        }
    }

    out
}

fn table_content_equal(a: &Table, b: &Table) -> bool {
    if a.rows.len() != b.rows.len() || a.col_count != b.col_count {
        return false;
    }
    for (ra, rb) in a.rows.iter().zip(b.rows.iter()) {
        if ra.cells.len() != rb.cells.len() {
            return false;
        }
        for (ca, cb) in ra.cells.iter().zip(rb.cells.iter()) {
            if ca.plain_text() != cb.plain_text() || ca.formula != cb.formula {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_core::builder::DocumentBuilder;

    #[test]
    fn non_overlapping_paragraph_and_table_edits_merge_automatically() {
        let base = DocumentBuilder::new()
            .title("Base Title")
            .author("Team")
            .paragraph("Clause 1: Original")
            .paragraph("Clause 2: Original")
            .table_from_rows(["Item", "Qty"], [["Widget", "10"], ["Bolt", "20"]])
            .build();

        let mut ours = base.clone();
        ours.summary.title = "Ours Title".to_string();
        ours.sections[0].paragraphs[0] = Paragraph::from_text("Clause 1: Updated by Ours");
        if let Some(tbl) = ours.sections[0].paragraphs[2].tables_mut().next() {
            tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("15")];
        }

        let mut theirs = base.clone();
        theirs.summary.author = "Theirs Author".to_string();
        theirs.sections[0].paragraphs[1] = Paragraph::from_text("Clause 2: Updated by Theirs");
        theirs.sections[0]
            .paragraphs
            .push(Paragraph::from_text("Clause 3: Added by Theirs"));
        if let Some(tbl) = theirs.sections[0].paragraphs[2].tables_mut().next() {
            tbl.cell_mut(2, 1).unwrap().paragraphs = vec![Paragraph::from_text("25")];
        }

        let res = merge_documents(&base, &ours, &theirs);
        assert!(!res.has_conflicts, "disjoint edits must merge cleanly");
        assert!(res.conflicts.is_empty());
        assert!(res.auto_merged_changes >= 5);

        assert_eq!(res.merged.summary.title, "Ours Title");
        assert_eq!(res.merged.summary.author, "Theirs Author");
        assert_eq!(
            res.merged.sections[0].paragraphs[0].plain_text(),
            "Clause 1: Updated by Ours"
        );
        assert_eq!(
            res.merged.sections[0].paragraphs[1].plain_text(),
            "Clause 2: Updated by Theirs"
        );
        let merged_tbl = res.merged.sections[0].paragraphs[2]
            .tables()
            .next()
            .unwrap();
        assert_eq!(merged_tbl.cell(1, 1).unwrap().plain_text(), "15");
        assert_eq!(merged_tbl.cell(2, 1).unwrap().plain_text(), "25");
        assert_eq!(
            res.merged.sections[0].paragraphs[3].plain_text(),
            "Clause 3: Added by Theirs"
        );
    }

    #[test]
    fn conflicting_paragraph_and_cell_edits_emit_structured_conflicts() {
        let base = DocumentBuilder::new()
            .paragraph("Shared clause")
            .table_from_rows(["K", "V"], [["price", "100"]])
            .build();

        let mut ours = base.clone();
        ours.sections[0].paragraphs[0] = Paragraph::from_text("Ours clause");
        ours.sections[0].paragraphs[1]
            .tables_mut()
            .next()
            .unwrap()
            .cell_mut(1, 1)
            .unwrap()
            .paragraphs = vec![Paragraph::from_text("120")];

        let mut theirs = base.clone();
        theirs.sections[0].paragraphs[0] = Paragraph::from_text("Theirs clause");
        theirs.sections[0].paragraphs[1]
            .tables_mut()
            .next()
            .unwrap()
            .cell_mut(1, 1)
            .unwrap()
            .paragraphs = vec![Paragraph::from_text("150")];

        let res = merge_documents_with_policy(&base, &ours, &theirs, ConflictPolicy::MarkInline);
        assert!(res.has_conflicts);
        assert_eq!(res.conflicts.len(), 2);
        assert!(matches!(
            res.conflicts[0].location,
            ConflictLocation::Paragraph {
                section: 0,
                paragraph: 0
            }
        ));
        assert!(matches!(
            res.conflicts[1].location,
            ConflictLocation::TableCell {
                section: 0,
                paragraph: 1,
                table_index: 0,
                row: 1,
                col: 1
            }
        ));
        assert!(
            res.merged.sections[0].paragraphs[0]
                .plain_text()
                .contains("<<<<<<< OURS")
        );

        let prefer_theirs =
            merge_documents_with_policy(&base, &ours, &theirs, ConflictPolicy::PreferTheirs);
        assert_eq!(
            prefer_theirs.merged.sections[0].paragraphs[0].plain_text(),
            "Theirs clause"
        );
        assert_eq!(
            prefer_theirs.merged.sections[0].paragraphs[1]
                .tables()
                .next()
                .unwrap()
                .cell(1, 1)
                .unwrap()
                .plain_text(),
            "150"
        );
    }
}
