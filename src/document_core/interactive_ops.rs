//! General-purpose interactive editing, layout-query, and conversion primitives for [`DocumentCore`].
//!
//! Provides atomic, undo-tracked operations required by full-featured HWP/HWPX editors:
//! - Paragraph block and unmerged table-column permutation & Korean Hangul collation sort
//! - Character overlap (`char_overlap`) insertion with validated size steps (`-8..=+5`)
//! - Caret-position multi-column definition query/edit and column-def break (`0x02`) insertion
//! - Date/time (`%dte`) and filename (`%pat`) code field insertion, bulk refresh, and in-place
//!   character conversion (preserving runs, formatting, and inline controls)
//! - Outline section numbering style update with immediate cache invalidation
//! - Distribution document (`ViewText`) conversion to editable state and encrypted export helpers

use crate::document_core::layout_cache::DirtyRegion;
use crate::document_core::{DocumentCore, DocumentEvent, UndoDelta, UndoEntry};
use crate::error::{Hwp2xError, Result};
use crate::model::{
    ColumnDef, FieldControl, FieldKind, InlineControl, NumberingDef, Paragraph, Run,
};
use crate::serializer::{EncryptOptions, serialize_hwp5_encrypted, serialize_hwpx_encrypted};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Upper bound on paragraphs or table cells permuted in a single atomic sort command.
pub const MAX_PERMUTED_ITEMS: usize = 20_000;

/// Minimum allowed relative inner character size step for character overlap (`-8` = -80%).
pub const CHAR_OVERLAP_MIN_SIZE_STEP: i8 = -8;

/// Maximum allowed relative inner character size step for character overlap (`+5` = +50%, 150% scale).
pub const CHAR_OVERLAP_MAX_SIZE_STEP: i8 = 5;

/// Maximum characters allowed in a single character-overlap compose control.
pub const MAX_CHAR_OVERLAP_CHARS: usize = 9;

/// Maximum code-field pairs accepted in one bulk refresh call.
pub const MAX_CODE_FIELD_UPDATES: usize = 1_024;

/// Maximum character length of a code field command or display text.
pub const MAX_CODE_FIELD_TEXT_CHARS: usize = 1_024;

/// Multi-column definition active at a specific paragraph position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDefInfo {
    #[serde(rename = "columnCount")]
    pub column_count: u16,
    #[serde(rename = "columnType")]
    pub column_type: u8,
    #[serde(rename = "sameWidth")]
    pub same_width: bool,
    pub spacing: i32,
    #[serde(rename = "defPara")]
    pub def_para: Option<usize>,
}

/// Result of a caret-position multi-column definition query or break insertion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParagraphSliceItem {
    pub section: usize,
    pub paragraph: usize,
    pub text: String,
    pub char_count: usize,
    pub has_table: bool,
    pub column_break: bool,
    pub page_break: bool,
}

/// Korean collation key mode for block/column sorting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum KoreanSortOrder {
    /// Standard Unicode / Korean dictionary order (choseong, jungseong, jongseong).
    #[default]
    SyllableStandard,
    /// Reverse jamo component priority (jongseong, jungseong, choseong).
    JamoFinalFirst,
    /// Raw Unicode scalar value codepoint order.
    CodePoint,
}

fn validate_permutation(order: &[u32]) -> Result<()> {
    if order.len() < 2 || order.len() > MAX_PERMUTED_ITEMS {
        return Err(Hwp2xError::Command(format!(
            "Sort permutation length ({}) must be in 2..={MAX_PERMUTED_ITEMS}",
            order.len()
        )));
    }
    let mut seen = vec![false; order.len()];
    for &from in order {
        match seen.get_mut(from as usize) {
            Some(slot) if !*slot => *slot = true,
            _ => {
                return Err(Hwp2xError::Command(
                    "Sort order is not a valid bijection over 0..len".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Compute a deterministic Korean Hangul / Unicode collation sort key for `text`.
///
/// Decomposes precomposed Hangul syllables (`U+AC00..=U+D7A3`) into `(choseong, jungseong, jongseong)`
/// tuples so dictionary order and final-first jamo order (`종성/중성/초성`) work deterministically
/// without external locale dependencies.
pub fn korean_sort_key(text: &str, order: KoreanSortOrder, reverse_chars: bool) -> Vec<u32> {
    let mut chars: Vec<char> = text.chars().collect();
    if reverse_chars {
        chars.reverse();
    }
    let mut key = Vec::with_capacity(chars.len() * 3);
    for ch in chars {
        let cp = ch as u32;
        if order != KoreanSortOrder::CodePoint && (0xAC00..=0xD7A3).contains(&cp) {
            let s = cp - 0xAC00;
            let cho = s / 588;
            let jung = (s % 588) / 28;
            let jong = s % 28;
            match order {
                KoreanSortOrder::SyllableStandard => {
                    key.push(0xAC00 + cho);
                    key.push(jung);
                    key.push(jong);
                }
                KoreanSortOrder::JamoFinalFirst => {
                    key.push(0xAC00 + jong);
                    key.push(jung);
                    key.push(cho);
                }
                KoreanSortOrder::CodePoint => unreachable!(),
            }
        } else {
            key.push(cp);
            key.push(0);
            key.push(0);
        }
    }
    key
}

fn validate_code_field_string(s: &str, label: &str) -> Result<()> {
    if s.chars().count() > MAX_CODE_FIELD_TEXT_CHARS {
        return Err(Hwp2xError::Command(format!(
            "{label} exceeds maximum length ({MAX_CODE_FIELD_TEXT_CHARS} chars)"
        )));
    }
    if s.chars().any(|c| c.is_control()) {
        return Err(Hwp2xError::Command(format!(
            "{label} must not contain control characters"
        )));
    }
    Ok(())
}

fn is_coldef_marker(run: &Run) -> bool {
    matches!(
        run.control,
        Some(InlineControl::Field(ref f)) if f.name == "__coldef__"
    )
}

fn parse_coldef_marker(f: &FieldControl) -> Option<(u16, u8, bool, i32)> {
    let mut parts = f.command.split(':');
    let count: u16 = parts.next()?.parse().ok()?;
    let col_type: u8 = parts.next()?.parse().ok()?;
    let same_width: bool = parts.next()? == "1";
    let spacing: i32 = parts.next()?.parse().ok()?;
    Some((count, col_type, same_width, spacing))
}

fn make_coldef_marker(count: u16, col_type: u8, same_width: bool, spacing_hu: i32) -> Run {
    Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Unknown("coldef".to_string()),
            name: "__coldef__".to_string(),
            command: format!("{count}:{col_type}:{}:{spacing_hu}", u8::from(same_width)),
            instruction: "0x02".to_string(),
            text: String::new(),
        }),
    )
}

fn is_code_field(f: &FieldControl) -> bool {
    matches!(f.kind, FieldKind::Date)
        || (matches!(f.kind, FieldKind::Unknown(ref k) if k == "path")
            && (f.name == "%pat" || f.command == "$F"))
}

fn insert_inline_control_at_char_offset(
    para: &mut Paragraph,
    char_offset: usize,
    control: InlineControl,
) -> usize {
    let mut pos = 0usize;
    for idx in 0..para.runs.len() {
        if para.runs[idx].control.is_some() {
            let ctrl_len = para.runs[idx].text.chars().count();
            if char_offset <= pos {
                let cs = para.runs[idx].char_shape_id;
                para.runs.insert(idx, Run::control(cs, control));
                return pos;
            }
            pos += ctrl_len;
            continue;
        }
        let run_chars = para.runs[idx].text.chars().count();
        if char_offset <= pos + run_chars {
            let local = char_offset - pos;
            let cs = para.runs[idx].char_shape_id;
            if local == 0 {
                para.runs.insert(idx, Run::control(cs, control));
            } else if local == run_chars {
                para.runs.insert(idx + 1, Run::control(cs, control));
            } else {
                let byte_idx = para.runs[idx]
                    .text
                    .char_indices()
                    .nth(local)
                    .map(|(b, _)| b)
                    .unwrap_or(para.runs[idx].text.len());
                let tail = para.runs[idx].text.split_off(byte_idx);
                para.runs.insert(idx + 1, Run::control(cs, control));
                para.runs.insert(idx + 2, Run::text(cs, tail));
            }
            return char_offset;
        }
        pos += run_chars;
    }
    let cs = para.runs.last().map(|r| r.char_shape_id).unwrap_or(0);
    para.runs.push(Run::control(cs, control));
    pos
}

impl DocumentCore {
    /// Opens an encrypted or plain document into [`DocumentCore`].
    pub fn from_bytes_with_password(bytes: &[u8], password: Option<&str>) -> Result<Self> {
        let doc = crate::parser::parse_bytes_with_password(bytes, password)?;
        Ok(Self::new(doc))
    }

    /// Exports this document as a password-encrypted HWP 5.0 (`EncryptVersion = 4`) binary.
    pub fn export_hwp5_encrypted(&self, password: &str, opts: &EncryptOptions) -> Result<Vec<u8>> {
        serialize_hwp5_encrypted(&self.document, password, opts)
    }

    /// Exports this document as a password-encrypted OASIS ODF 1.2 / HWPX ZIP archive.
    pub fn export_hwpx_encrypted(&self, password: &str, opts: &EncryptOptions) -> Result<Vec<u8>> {
        serialize_hwpx_encrypted(&self.document, password, opts)
    }

    fn commit_mutation<T, F>(
        &mut self,
        label: impl Into<String>,
        dirty: DirtyRegion,
        f: F,
    ) -> Result<T>
    where
        F: FnOnce(&mut crate::model::Document) -> Result<T>,
    {
        let snapshot = self.document.clone();
        match f(&mut self.document) {
            Ok(val) => {
                let rev_before = self.revision;
                self.revision += 1;
                let rev_after = self.revision;
                let lbl = label.into();
                self.push_undo_entry(UndoEntry {
                    label: lbl.clone(),
                    revision_before: rev_before,
                    revision_after: rev_after,
                    command_count: 1,
                    dirty,
                    delta: UndoDelta::FullDocument(Box::new(snapshot)),
                });
                self.redo_stack.clear();
                self.mark_layout_dirty(dirty);
                self.events.push(DocumentEvent::Committed {
                    label: lbl,
                    revision: rev_after,
                    dirty,
                });
                Ok(val)
            }
            Err(e) => {
                self.document = snapshot;
                Err(e)
            }
        }
    }

    /// Permutes contiguous paragraphs `start..start+order.len()` in `section_idx` according to
    /// `order`, where `order[i]` names the old relative index moving to new slot `i`.
    ///
    /// Rejects non-permutations, out-of-range slices, and paragraphs carrying section/column breaks.
    pub fn permute_paragraphs(
        &mut self,
        section_idx: usize,
        start: usize,
        order: &[u32],
    ) -> Result<usize> {
        validate_permutation(order)?;
        let count = order.len();
        self.commit_mutation("PermuteParagraphs", DirtyRegion::Full, |doc| {
            let sec = doc.sections.get_mut(section_idx).ok_or_else(|| {
                Hwp2xError::Command(format!("Section index {section_idx} out of range"))
            })?;
            let end = start
                .checked_add(count)
                .filter(|&e| e <= sec.paragraphs.len())
                .ok_or_else(|| {
                    Hwp2xError::Command("Paragraph permutation range out of bounds".to_string())
                })?;
            if sec.paragraphs[start..end]
                .iter()
                .any(|p| p.column_break || p.page_break || p.runs.iter().any(is_coldef_marker))
            {
                return Err(Hwp2xError::Command(
                    "Cannot sort paragraphs carrying section, page, or column definitions"
                        .to_string(),
                ));
            }
            let mut old: Vec<Option<Paragraph>> =
                sec.paragraphs.drain(start..end).map(Some).collect();
            let moved: Vec<Paragraph> = order
                .iter()
                .filter_map(|&from| old[from as usize].take())
                .collect();
            sec.paragraphs.splice(start..start, moved);
            Ok(count)
        })
    }

    /// Sorts contiguous paragraphs `start..end` using Korean syllable/jamo or codepoint collation,
    /// returning the applied permutation vector.
    pub fn sort_paragraphs_korean(
        &mut self,
        section_idx: usize,
        start: usize,
        end: usize,
        order_kind: KoreanSortOrder,
        descending: bool,
        reverse_chars: bool,
    ) -> Result<Vec<u32>> {
        let sec = self.document.sections.get(section_idx).ok_or_else(|| {
            Hwp2xError::Command(format!("Section index {section_idx} out of range"))
        })?;
        if end > sec.paragraphs.len() || end.saturating_sub(start) < 2 {
            return Err(Hwp2xError::Command(
                "Need at least 2 paragraphs in range to sort".to_string(),
            ));
        }
        let mut keyed: Vec<(u32, Vec<u32>)> = sec.paragraphs[start..end]
            .iter()
            .enumerate()
            .map(|(i, p)| {
                (
                    i as u32,
                    korean_sort_key(&p.plain_text(), order_kind, reverse_chars),
                )
            })
            .collect();
        keyed.sort_by(|a, b| {
            let ord = a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0));
            if descending { ord.reverse() } else { ord }
        });
        let perm: Vec<u32> = keyed.into_iter().map(|(idx, _)| idx).collect();
        self.permute_paragraphs(section_idx, start, &perm)?;
        Ok(perm)
    }

    /// Permutes paragraph payloads across a single unmerged table column (`cells` = `(row, col)` pairs).
    ///
    /// Preserves cell widths, borders, and table structure while moving only cell paragraphs.
    pub fn permute_cell_paragraphs(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        cells: &[(usize, usize)],
        order: &[u32],
    ) -> Result<usize> {
        if cells.len() != order.len() {
            return Err(Hwp2xError::Command(
                "Cell coordinate list and permutation length must match".to_string(),
            ));
        }
        validate_permutation(order)?;
        let count = cells.len();
        self.commit_mutation("PermuteCellParagraphs", DirtyRegion::Full, |doc| {
            let para = doc
                .sections
                .get_mut(section_idx)
                .and_then(|s| s.paragraphs.get_mut(para_idx))
                .ok_or_else(|| {
                    Hwp2xError::Command("Table paragraph index out of range".to_string())
                })?;
            let table = para
                .runs
                .iter_mut()
                .find_map(|r| match r.control.as_mut() {
                    Some(InlineControl::Table(t)) => Some(t.as_mut()),
                    _ => None,
                })
                .ok_or_else(|| {
                    Hwp2xError::Command("Paragraph does not contain a table".to_string())
                })?;

            let mut target_col: Option<usize> = None;
            let mut seen_coords: HashSet<(usize, usize)> = HashSet::new();
            for &(r, c) in cells {
                let cell = table
                    .rows
                    .get(r)
                    .and_then(|row| row.cells.get(c))
                    .ok_or_else(|| {
                        Hwp2xError::Command("Table cell index out of range".to_string())
                    })?;
                if !seen_coords.insert((r, c))
                    || cell.col_span != 1
                    || cell.row_span != 1
                    || *target_col.get_or_insert(c) != c
                {
                    return Err(Hwp2xError::Command(
                        "Sorted table cells must be distinct unmerged cells in one column"
                            .to_string(),
                    ));
                }
            }

            let mut old: Vec<Option<Vec<Paragraph>>> = cells
                .iter()
                .map(|&(r, c)| Some(std::mem::take(&mut table.rows[r].cells[c].paragraphs)))
                .collect();
            for (&(r, c), &from) in cells.iter().zip(order) {
                table.rows[r].cells[c].paragraphs = old[from as usize].take().unwrap_or_default();
            }
            Ok(count)
        })
    }

    /// Inserts a character overlap (`char_overlap`) inline control at `(section_idx, para_idx, char_offset)`.
    ///
    /// Enforces `1..=9` characters, `border_shape <= 13`, and `inner_size_step` in `-8..=+5`
    /// (50%..150% scale in 10% increments, fail-closed without mutating the document on out-of-range inputs).
    #[allow(clippy::too_many_arguments)]
    pub fn insert_char_overlap(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        char_offset: usize,
        chars: &str,
        border_shape: u8,
        inner_size_step: i8,
        overlap_inside_shape: bool,
    ) -> Result<usize> {
        let char_count = chars.chars().count();
        if char_count == 0 || char_count > MAX_CHAR_OVERLAP_CHARS {
            return Err(Hwp2xError::Command(format!(
                "Character overlap requires 1..={MAX_CHAR_OVERLAP_CHARS} characters, got {char_count}"
            )));
        }
        if chars.chars().any(|c| c.is_control()) {
            return Err(Hwp2xError::Command(
                "Character overlap text must not contain control characters".to_string(),
            ));
        }
        if border_shape > 13
            || !(CHAR_OVERLAP_MIN_SIZE_STEP..=CHAR_OVERLAP_MAX_SIZE_STEP).contains(&inner_size_step)
        {
            return Err(Hwp2xError::Command(format!(
                "Character overlap shape ({border_shape}) or inner size step ({inner_size_step}) out of bounds (shape 0..=13, step {CHAR_OVERLAP_MIN_SIZE_STEP}..={CHAR_OVERLAP_MAX_SIZE_STEP})"
            )));
        }
        let scale_pct = 100i16 + i16::from(inner_size_step) * 10;
        self.commit_mutation("InsertCharOverlap", DirtyRegion::Full, |doc| {
            let para = doc
                .sections
                .get_mut(section_idx)
                .and_then(|s| s.paragraphs.get_mut(para_idx))
                .ok_or_else(|| Hwp2xError::Command("Paragraph index out of range".to_string()))?;
            let ctrl = InlineControl::Field(FieldControl {
                kind: FieldKind::Unknown("char_overlap".to_string()),
                name: "char_overlap".to_string(),
                command: format!(
                    "shape={border_shape};step={inner_size_step};scale={scale_pct};inside={}",
                    u8::from(overlap_inside_shape)
                ),
                instruction: format!("{scale_pct}%"),
                text: chars.to_string(),
            });
            let inserted_pos = insert_inline_control_at_char_offset(para, char_offset, ctrl);
            Ok(inserted_pos)
        })
    }

    /// Queries the multi-column definition active at `(section_idx, para_idx)`.
    pub fn get_column_def_at(&self, section_idx: usize, para_idx: usize) -> Result<ColumnDefInfo> {
        let sec = self.document.sections.get(section_idx).ok_or_else(|| {
            Hwp2xError::Command(format!("Section index {section_idx} out of range"))
        })?;
        if para_idx >= sec.paragraphs.len() {
            return Err(Hwp2xError::Command(format!(
                "Paragraph index {para_idx} out of range"
            )));
        }
        let mut found: Option<(usize, u16, u8, bool, i32)> = None;
        for (idx, p) in sec.paragraphs.iter().enumerate().take(para_idx + 1) {
            for r in &p.runs {
                if let Some(InlineControl::Field(ref f)) = r.control
                    && f.name == "__coldef__"
                    && let Some((cnt, ctype, sw, sp)) = parse_coldef_marker(f)
                {
                    found = Some((idx, cnt, ctype, sw, sp));
                }
            }
        }
        if let Some((def_para, column_count, column_type, same_width, spacing)) = found {
            Ok(ColumnDefInfo {
                column_count,
                column_type,
                same_width,
                spacing,
                def_para: Some(def_para),
            })
        } else {
            Ok(ColumnDefInfo {
                column_count: sec.column_def.count.max(1),
                column_type: 0,
                same_width: sec.column_def.same_width,
                spacing: sec.column_def.gap.0,
                def_para: None,
            })
        }
    }

    /// Updates the multi-column definition governing `(section_idx, para_idx)` without clobbering
    /// other independent column-definition spans in the same section.
    pub fn set_column_def_at(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        column_count: u16,
        column_type: u8,
        same_width: bool,
        spacing_hu: i32,
    ) -> Result<usize> {
        if column_count == 0 || column_count > 8 {
            return Err(Hwp2xError::Command(format!(
                "column_count must be 1..=8, got {column_count}"
            )));
        }
        if column_type > 2 {
            return Err(Hwp2xError::Command(format!(
                "column_type must be 0..=2, got {column_type}"
            )));
        }
        if !(0..=i32::from(i16::MAX)).contains(&spacing_hu) {
            return Err(Hwp2xError::Command(format!(
                "spacing_hu must be 0..={}, got {spacing_hu}",
                i16::MAX
            )));
        }
        self.commit_mutation("SetColumnDefAt", DirtyRegion::Full, |doc| {
            let sec = doc.sections.get_mut(section_idx).ok_or_else(|| {
                Hwp2xError::Command(format!("Section index {section_idx} out of range"))
            })?;
            if para_idx >= sec.paragraphs.len() {
                return Err(Hwp2xError::Command(format!(
                    "Paragraph index {para_idx} out of range"
                )));
            }
            for idx in (0..=para_idx).rev() {
                for r in sec.paragraphs[idx].runs.iter_mut().rev() {
                    if let Some(InlineControl::Field(ref mut f)) = r.control
                        && f.name == "__coldef__"
                    {
                        f.command = format!(
                            "{column_count}:{column_type}:{}:{spacing_hu}",
                            u8::from(same_width)
                        );
                        if idx == 0 {
                            sec.column_def = ColumnDef {
                                count: column_count,
                                gap: HwpUnit(spacing_hu),
                                same_width,
                                separator_line: sec.column_def.separator_line,
                            };
                        }
                        return Ok(idx);
                    }
                }
            }
            // No prior paragraph-level column definition exists: update section default and attach at para 0.
            sec.column_def = ColumnDef {
                count: column_count,
                gap: HwpUnit(spacing_hu),
                same_width,
                separator_line: sec.column_def.separator_line,
            };
            sec.paragraphs[0].runs.insert(
                0,
                make_coldef_marker(column_count, column_type, same_width, spacing_hu),
            );
            Ok(0)
        })
    }

    /// Inserts an independent multi-column definition break (`0x02`) at `(section_idx, para_idx, char_offset)`.
    ///
    /// Inherits the active column definition from the preceding paragraph and rejects duplicate
    /// breaks or definitions on the same target paragraph.
    pub fn insert_column_def_break(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        char_offset: usize,
    ) -> Result<usize> {
        let active = self.get_column_def_at(section_idx, para_idx)?;
        self.commit_mutation("InsertColumnDefBreak", DirtyRegion::Full, |doc| {
            let sec = doc.sections.get_mut(section_idx).ok_or_else(|| {
                Hwp2xError::Command(format!("Section index {section_idx} out of range"))
            })?;
            let para = sec.paragraphs.get(para_idx).ok_or_else(|| {
                Hwp2xError::Command(format!("Paragraph index {para_idx} out of range"))
            })?;
            let full_text = para.plain_text();
            let char_len = full_text.chars().count();
            let offset = char_offset.min(char_len);
            let is_last = para_idx + 1 == sec.paragraphs.len();
            let target_idx = if offset == 0 { para_idx } else { para_idx + 1 };
            let splits = offset != 0 && (is_last || offset != char_len);

            if !splits {
                let target = &sec.paragraphs[target_idx];
                if target.column_break
                    || target.page_break
                    || target.runs.iter().any(is_coldef_marker)
                {
                    return Err(Hwp2xError::Command(
                        "Target paragraph already carries a break or column definition".to_string(),
                    ));
                }
            } else {
                let mut left_text = String::new();
                let mut right_text = String::new();
                for (i, ch) in full_text.chars().enumerate() {
                    if i < offset {
                        left_text.push(ch);
                    } else {
                        right_text.push(ch);
                    }
                }
                let ps_id = sec.paragraphs[para_idx].para_shape_id;
                let st_id = sec.paragraphs[para_idx].style_id;
                let cs_id = sec.paragraphs[para_idx]
                    .runs
                    .first()
                    .map(|r| r.char_shape_id)
                    .unwrap_or(0);
                sec.paragraphs[para_idx].runs = vec![Run::text(cs_id, left_text)];
                let mut right_para = Paragraph::from_text(right_text);
                right_para.para_shape_id = ps_id;
                right_para.style_id = st_id;
                if let Some(first) = right_para.runs.first_mut() {
                    first.char_shape_id = cs_id;
                }
                sec.paragraphs.insert(target_idx, right_para);
            }

            let target = &mut sec.paragraphs[target_idx];
            target.column_break = true;
            target.runs.insert(
                0,
                make_coldef_marker(
                    active.column_count,
                    active.column_type,
                    active.same_width,
                    active.spacing,
                ),
            );
            Ok(target_idx)
        })
    }

    /// Inserts a date/time code field (`%dte`) with `format_command` and initial `display_text`.
    pub fn insert_date_field(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        char_offset: usize,
        format_command: &str,
        display_text: &str,
    ) -> Result<usize> {
        validate_code_field_string(format_command, "date format command")?;
        validate_code_field_string(display_text, "date field text")?;
        self.commit_mutation("InsertDateField", DirtyRegion::Full, |doc| {
            let para = doc
                .sections
                .get_mut(section_idx)
                .and_then(|s| s.paragraphs.get_mut(para_idx))
                .ok_or_else(|| Hwp2xError::Command("Paragraph index out of range".to_string()))?;
            let ctrl = InlineControl::Field(FieldControl {
                kind: FieldKind::Date,
                name: "%dte".to_string(),
                command: format_command.to_string(),
                instruction: String::new(),
                text: display_text.to_string(),
            });
            let pos = insert_inline_control_at_char_offset(para, char_offset, ctrl);
            Ok(pos + display_text.chars().count())
        })
    }

    /// Inserts a filename code field (`%pat`, command `$F`) with `display_text`.
    pub fn insert_filename_field(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        char_offset: usize,
        editable: bool,
        display_text: &str,
    ) -> Result<usize> {
        validate_code_field_string(display_text, "filename field text")?;
        self.commit_mutation("InsertFileNameField", DirtyRegion::Full, |doc| {
            let para = doc
                .sections
                .get_mut(section_idx)
                .and_then(|s| s.paragraphs.get_mut(para_idx))
                .ok_or_else(|| Hwp2xError::Command("Paragraph index out of range".to_string()))?;
            let ctrl = InlineControl::Field(FieldControl {
                kind: FieldKind::Unknown("path".to_string()),
                name: "%pat".to_string(),
                command: "$F".to_string(),
                instruction: if editable {
                    "editable".to_string()
                } else {
                    String::new()
                },
                text: display_text.to_string(),
            });
            let pos = insert_inline_control_at_char_offset(para, char_offset, ctrl);
            Ok(pos + display_text.chars().count())
        })
    }

    /// Bulk-refreshes `%dte` / `%pat` (`$F`) code fields by document field ordinal in one atomic transaction.
    ///
    /// Rejects out-of-range ordinals, duplicate ordinals, or non-code fields fail-closed without mutating.
    pub fn set_code_field_texts(&mut self, updates: &[(usize, String)]) -> Result<usize> {
        if updates.len() > MAX_CODE_FIELD_UPDATES {
            return Err(Hwp2xError::Command(format!(
                "Code field refresh exceeds maximum batch size ({MAX_CODE_FIELD_UPDATES})"
            )));
        }
        let mut seen = HashSet::new();
        for (ord, text) in updates {
            validate_code_field_string(text, "code field text")?;
            if !seen.insert(*ord) {
                return Err(Hwp2xError::Command(format!(
                    "Duplicate field ordinal {ord} in code field update batch"
                )));
            }
        }
        self.commit_mutation("SetCodeFieldTexts", DirtyRegion::Full, |doc| {
            let mut fields: Vec<&mut FieldControl> = Vec::new();
            for sec in &mut doc.sections {
                for p in &mut sec.paragraphs {
                    collect_fields_in_paragraph_mut(p, &mut fields);
                }
            }
            for &(ord, _) in updates {
                let f = fields.get(ord).ok_or_else(|| {
                    Hwp2xError::Command(format!("Field ordinal {ord} out of range"))
                })?;
                if !is_code_field(f) {
                    return Err(Hwp2xError::Command(format!(
                        "Field ordinal {ord} is not a %dte or %pat($F) code field"
                    )));
                }
            }
            let mut changed = 0usize;
            for (ord, new_text) in updates {
                if fields[*ord].text != *new_text {
                    fields[*ord].text.clone_from(new_text);
                    changed += 1;
                }
            }
            Ok(changed)
        })
    }

    /// Converts characters in-place inside `(section_idx, para_idx)` without altering run boundaries,
    /// `char_shape_id`, or any inline controls.
    ///
    /// Requires `new_text` to match the paragraph's text-run character count and per-character UTF-16
    /// length, rejecting mismatches fail-closed without modifying the document.
    pub fn convert_paragraph_chars(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        new_text: &str,
    ) -> Result<bool> {
        let new_chars: Vec<char> = new_text.chars().collect();
        self.commit_mutation("ConvertParagraphChars", DirtyRegion::Full, |doc| {
            let para = doc
                .sections
                .get_mut(section_idx)
                .and_then(|s| s.paragraphs.get_mut(para_idx))
                .ok_or_else(|| Hwp2xError::Command("Paragraph index out of range".to_string()))?;

            let old_chars: Vec<char> = para
                .runs
                .iter()
                .filter(|r| r.control.is_none())
                .flat_map(|r| r.text.chars())
                .collect();
            if old_chars.len() != new_chars.len() {
                return Err(Hwp2xError::Command(format!(
                    "In-place conversion length mismatch: expected {} chars, got {}",
                    old_chars.len(),
                    new_chars.len()
                )));
            }
            for (old_c, new_c) in old_chars.iter().zip(new_chars.iter()) {
                if old_c.len_utf16() != new_c.len_utf16() {
                    return Err(Hwp2xError::Command(
                        "In-place conversion requires identical UTF-16 code unit lengths"
                            .to_string(),
                    ));
                }
                if old_c != new_c && (old_c.is_control() || new_c.is_control()) {
                    return Err(Hwp2xError::Command(
                        "In-place conversion cannot alter control characters".to_string(),
                    ));
                }
            }
            if old_chars == new_chars {
                return Ok(false);
            }

            let mut cursor = 0usize;
            for r in &mut para.runs {
                if r.control.is_none() {
                    let count = r.text.chars().count();
                    let replaced: String = new_chars[cursor..cursor + count].iter().collect();
                    r.text = replaced;
                    cursor += count;
                }
            }
            Ok(true)
        })
    }

    /// Updates or registers an outline `NumberingDef` in `doc_info.numberings` and invalidates
    /// layout/index caches so outline section numbering immediately reflects the rebuilt styles.
    pub fn set_outline_numbering_style(
        &mut self,
        numbering_id: u16,
        start: u16,
        formats: Vec<String>,
    ) -> Result<()> {
        if formats.is_empty() || formats.len() > 10 {
            return Err(Hwp2xError::Command(format!(
                "Outline numbering formats must contain 1..=10 levels, got {}",
                formats.len()
            )));
        }
        self.commit_mutation("SetOutlineNumberingStyle", DirtyRegion::Full, |doc| {
            if let Some(existing) = doc
                .doc_info
                .numberings
                .iter_mut()
                .find(|n| n.id == numbering_id)
            {
                existing.start = start.max(1);
                existing.formats = formats;
            } else {
                doc.doc_info.numberings.push(NumberingDef {
                    id: numbering_id,
                    start: start.max(1),
                    formats,
                });
            }
            Ok(())
        })
    }

    /// Returns `true` when this document carries a distribution (`ViewText`) read-only flag.
    pub fn is_distribution(&self) -> bool {
        self.document
            .summary
            .keywords
            .split(',')
            .any(|k| k.trim().eq_ignore_ascii_case("distribution"))
            || self
                .document
                .unsupported_elements
                .iter()
                .any(|u| u.eq_ignore_ascii_case("distribution") || u.contains("ViewText"))
    }

    /// Converts a distribution (`ViewText`) document into a normal editable document in one undo step.
    pub fn convert_to_editable(&mut self) -> Result<bool> {
        let was_dist = self.is_distribution();
        self.commit_mutation("ConvertToEditable", DirtyRegion::Full, |doc| {
            let kept: Vec<&str> = doc
                .summary
                .keywords
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty() && !k.eq_ignore_ascii_case("distribution"))
                .collect();
            doc.summary.keywords = kept.join(", ");
            doc.unsupported_elements
                .retain(|u| !u.eq_ignore_ascii_case("distribution") && !u.contains("ViewText"));
            Ok(was_dist)
        })
    }

    /// Reads a bounded range of paragraphs from `section_idx` starting at `start` (up to `count`)
    /// for host embedding, copilot context, and inspection protocols.
    pub fn read_paragraph_range(
        &self,
        section_idx: usize,
        start: usize,
        count: usize,
    ) -> Result<Vec<ParagraphSliceItem>> {
        let sec = self.document.sections.get(section_idx).ok_or_else(|| {
            Hwp2xError::Command(format!("Section index {section_idx} out of range"))
        })?;
        let capped = count.min(1_000);
        let end = start.saturating_add(capped).min(sec.paragraphs.len());
        let mut out = Vec::with_capacity(end.saturating_sub(start));
        for (idx, p) in sec.paragraphs.iter().enumerate().take(end).skip(start) {
            let text = p.plain_text();
            let char_count = text.chars().count();
            let has_table = p
                .runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::Table(_))));
            out.push(ParagraphSliceItem {
                section: section_idx,
                paragraph: idx,
                text,
                char_count,
                has_table,
                column_break: p.column_break,
                page_break: p.page_break,
            });
        }
        Ok(out)
    }
}

fn collect_fields_in_paragraph_mut<'a>(
    para: &'a mut Paragraph,
    out: &mut Vec<&'a mut FieldControl>,
) {
    for r in &mut para.runs {
        match r.control.as_mut() {
            Some(InlineControl::Field(f)) => out.push(f),
            Some(InlineControl::Table(t)) => {
                for row in &mut t.rows {
                    for cell in &mut row.cells {
                        for cp in &mut cell.paragraphs {
                            collect_fields_in_paragraph_mut(cp, out);
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for tp in &mut tb.paragraphs {
                    collect_fields_in_paragraph_mut(tp, out);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Document, Table};

    #[test]
    fn korean_sort_and_block_and_table_column_permutation() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs = vec![
            Paragraph::from_text("다람쥐"),
            Paragraph::from_text("가나다"),
            Paragraph::from_text("나비"),
        ];
        let mut core = DocumentCore::new(doc);
        let perm = core
            .sort_paragraphs_korean(0, 0, 3, KoreanSortOrder::SyllableStandard, false, false)
            .expect("sort korean");
        assert_eq!(perm, vec![1, 2, 0]);
        assert_eq!(
            core.document().sections[0].paragraphs[0].plain_text(),
            "가나다"
        );
        assert_eq!(
            core.document().sections[0].paragraphs[1].plain_text(),
            "나비"
        );
        assert_eq!(
            core.document().sections[0].paragraphs[2].plain_text(),
            "다람쥐"
        );

        // Reject invalid permutation fail-closed
        assert!(core.permute_paragraphs(0, 0, &[0, 0, 1]).is_err());

        // Table column permutation preserves cell structure
        let mut t = Table::new_grid(1, 3, 2, HwpUnit::from_mm(120.0));
        t.rows[0].cells[0].paragraphs = vec![Paragraph::from_text("하늘")];
        t.rows[1].cells[0].paragraphs = vec![Paragraph::from_text("구름")];
        t.rows[2].cells[0].paragraphs = vec![Paragraph::from_text("바람")];
        core.document_mut().sections[0]
            .paragraphs
            .push(Paragraph::with_table(t));
        let tbl_para = core.document().sections[0].paragraphs.len() - 1;
        let moved = core
            .permute_cell_paragraphs(0, tbl_para, &[(0, 0), (1, 0), (2, 0)], &[1, 2, 0])
            .expect("permute table column");
        assert_eq!(moved, 3);
        assert!(core.undo());
    }

    #[test]
    fn char_overlap_bounds_column_def_break_code_fields_and_in_place_conversion() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs = vec![Paragraph::from_text("Hello World")];
        let mut core = DocumentCore::new(doc);

        // char_overlap bounds: -8..=+5 accepted, -9 and +6 rejected fail-closed
        assert!(
            core.insert_char_overlap(0, 0, 0, "가나", 1, 5, true)
                .is_ok()
        );
        assert!(
            core.insert_char_overlap(0, 0, 0, "가나", 1, -8, false)
                .is_ok()
        );
        assert!(
            core.insert_char_overlap(0, 0, 0, "가나", 1, 6, true)
                .is_err()
        );
        assert!(
            core.insert_char_overlap(0, 0, 0, "가나", 1, -9, true)
                .is_err()
        );
        assert!(
            core.insert_char_overlap(0, 0, 0, "1234567890", 0, 0, false)
                .is_err()
        );

        // Column def break & independent per-span column definition edit
        let new_para = core
            .insert_column_def_break(0, 0, 5)
            .expect("insert column def break");
        assert_eq!(new_para, 1);
        core.set_column_def_at(0, 1, 3, 1, true, 1200)
            .expect("set 3 cols on span 2");
        let span1 = core.get_column_def_at(0, 0).expect("span1");
        let span2 = core.get_column_def_at(0, 1).expect("span2");
        assert_eq!(span1.column_count, 1);
        assert_eq!(span2.column_count, 3);
        assert_eq!(span2.column_type, 1);
        assert_eq!(span2.def_para, Some(1));

        // Date (%dte) & filename (%pat) code fields + bulk refresh
        let end_off = core
            .insert_date_field(0, 0, 0, "yyyy-MM-dd", "2026-12-26")
            .expect("insert date field");
        assert!(end_off >= 10);
        let _ = core
            .insert_filename_field(0, 0, 0, true, "draft.hwpx")
            .expect("insert filename field");

        // Locate field ordinals for %pat and %dte
        let mut code_ordinals = Vec::new();
        let mut ord = 0usize;
        for s in &core.document().sections {
            for p in &s.paragraphs {
                for r in &p.runs {
                    if let Some(InlineControl::Field(ref f)) = r.control {
                        if f.name == "%dte" {
                            code_ordinals.push((ord, "2027-01-01".to_string()));
                        } else if f.name == "%pat" {
                            code_ordinals.push((ord, "final.hwpx".to_string()));
                        }
                        ord += 1;
                    }
                }
            }
        }
        assert_eq!(code_ordinals.len(), 2);
        let changed = core
            .set_code_field_texts(&code_ordinals)
            .expect("refresh code fields");
        assert_eq!(changed, 2);

        // In-place character conversion preserves controls and rejects length mismatches
        let before_runs = core.document().sections[0].paragraphs[1].runs.len();
        let old_p1: String = core.document().sections[0].paragraphs[1]
            .runs
            .iter()
            .filter(|r| r.control.is_none())
            .map(|r| r.text.as_str())
            .collect();
        let upper = old_p1.to_ascii_uppercase();
        assert!(
            core.convert_paragraph_chars(0, 1, &upper)
                .expect("in-place upper")
        );
        assert_eq!(
            core.document().sections[0].paragraphs[1].runs.len(),
            before_runs
        );
        assert!(core.convert_paragraph_chars(0, 1, "too-short").is_err());

        // Outline numbering style rebuild + distribution conversion
        core.set_outline_numbering_style(0, 1, vec!["^1.".into(), "^1.^2.".into()])
            .expect("outline style");
        core.document_mut().summary.keywords = "distribution".to_string();
        assert!(core.is_distribution());
        assert!(core.convert_to_editable().expect("convert editable"));
        assert!(!core.is_distribution());
    }
}
