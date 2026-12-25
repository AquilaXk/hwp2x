//! Fluent, ergonomic [`DocumentBuilder`] for constructing clean-room HWP/HWPX/HML documents.

use crate::document_core::DocumentCore;
use crate::model::{
    Alignment, ApplyPageTarget, CharShape, Document, EquationObject, FieldControl, FieldKind,
    HeaderFooter, HeadingKind, InlineControl, PageDef, ParaShape, Paragraph, Run, Section, Table,
    UnderlineKind,
};
use crate::units::{ColorRef, HwpUnit};

/// Typography and spacing options for [`DocumentBuilder::styled_paragraph`].
#[derive(Debug, Clone)]
pub struct ParagraphStyle {
    pub font_size_pt: f64,
    pub bold: bool,
    pub italic: bool,
    pub underline: UnderlineKind,
    pub color: ColorRef,
    pub alignment: Alignment,
    pub space_before_pt: f64,
    pub space_after_pt: f64,
    pub line_spacing_percent: i32,
    pub page_break_before: bool,
}

impl Default for ParagraphStyle {
    fn default() -> Self {
        Self {
            font_size_pt: 10.0,
            bold: false,
            italic: false,
            underline: UnderlineKind::None,
            color: ColorRef::BLACK,
            alignment: Alignment::Justify,
            space_before_pt: 0.0,
            space_after_pt: 4.0,
            line_spacing_percent: 160,
            page_break_before: false,
        }
    }
}

impl ParagraphStyle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn font_size_pt(mut self, pt: f64) -> Self {
        self.font_size_pt = pt.max(4.0);
        self
    }

    pub fn bold(mut self, bold: bool) -> Self {
        self.bold = bold;
        self
    }

    pub fn italic(mut self, italic: bool) -> Self {
        self.italic = italic;
        self
    }

    pub fn underline(mut self, underline: UnderlineKind) -> Self {
        self.underline = underline;
        self
    }

    pub fn color(mut self, color: ColorRef) -> Self {
        self.color = color;
        self
    }

    pub fn alignment(mut self, alignment: Alignment) -> Self {
        self.alignment = alignment;
        self
    }

    pub fn space_before_pt(mut self, pt: f64) -> Self {
        self.space_before_pt = pt.max(0.0);
        self
    }

    pub fn space_after_pt(mut self, pt: f64) -> Self {
        self.space_after_pt = pt.max(0.0);
        self
    }

    pub fn line_spacing_percent(mut self, percent: i32) -> Self {
        self.line_spacing_percent = percent.max(100);
        self
    }

    pub fn page_break_before(mut self, enabled: bool) -> Self {
        self.page_break_before = enabled;
        self
    }
}

/// Fluent builder for constructing clean-room [`Document`] and [`DocumentCore`] instances.
///
/// # Example
/// ```
/// use hwp2x::DocumentBuilder;
///
/// let core = DocumentBuilder::new()
///     .title("Quarterly Report")
///     .heading(1, "Summary")
///     .paragraph("Clean-room HWP/HWPX document engine.")
///     .table_from_rows(["Item", "Amount"], [["Total", "1000"]])
///     .build_core();
///
/// assert_eq!(core.info().table_count, 1);
/// assert!(core.export_hwpx().is_ok());
/// ```
#[derive(Debug, Clone)]
pub struct DocumentBuilder {
    doc: Document,
    next_table_id: u32,
}

impl Default for DocumentBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl DocumentBuilder {
    /// Creates a new empty document builder initialized with a single A4 section.
    pub fn new() -> Self {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs.clear();
        Self {
            doc,
            next_table_id: 1,
        }
    }

    /// Sets the document title metadata.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.doc.summary.title = title.into();
        self
    }

    /// Sets the document author metadata.
    pub fn author(mut self, author: impl Into<String>) -> Self {
        self.doc.summary.author = author.into();
        self
    }

    /// Sets the document subject metadata.
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.doc.summary.subject = subject.into();
        self
    }

    /// Sets the document keywords metadata.
    pub fn keywords(mut self, keywords: impl Into<String>) -> Self {
        self.doc.summary.keywords = keywords.into();
        self
    }

    /// Configures page dimensions (in millimeters) and orientation for the active section.
    pub fn page_size(mut self, width_mm: f64, height_mm: f64, landscape: bool) -> Self {
        let sec = self.current_section_mut();
        sec.page_def = PageDef {
            width: HwpUnit::from_mm(width_mm),
            height: HwpUnit::from_mm(height_mm),
            landscape,
            ..sec.page_def
        };
        self
    }

    /// Adds a page header to the active section.
    pub fn header(mut self, text: impl Into<String>) -> Self {
        self.current_section_mut().headers.push(HeaderFooter {
            is_footer: false,
            target: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text(text)],
        });
        self
    }

    /// Adds a page footer to the active section.
    pub fn footer(mut self, text: impl Into<String>) -> Self {
        self.current_section_mut().footers.push(HeaderFooter {
            is_footer: true,
            target: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text(text)],
        });
        self
    }

    /// Starts a new document section (ensuring the previous section has at least one paragraph).
    pub fn new_section(mut self) -> Self {
        if let Some(prev) = self.doc.sections.last_mut()
            && prev.paragraphs.is_empty()
        {
            prev.paragraphs.push(Paragraph::default());
        }
        let idx = self.doc.sections.len();
        self.doc.sections.push(Section::new(idx));
        self
    }

    /// Appends a styled heading paragraph (`level` 1..=6).
    pub fn heading(mut self, level: u8, text: impl Into<String>) -> Self {
        let clamped = level.clamp(1, 6);
        let (size_pt, before_pt, after_pt) = match clamped {
            1 => (18.0, 8.0, 6.0),
            2 => (15.0, 6.0, 4.0),
            3 => (13.0, 4.0, 3.0),
            _ => (11.0, 3.0, 2.0),
        };
        let cs_id = self.intern_char_shape(CharShape {
            base_size: HwpUnit::from_pt(size_pt),
            bold: true,
            text_color: ColorRef::rgb(22, 48, 92),
            ..CharShape::default()
        });
        let ps_id = self.intern_para_shape(ParaShape {
            alignment: Alignment::Left,
            space_before: HwpUnit::from_pt(before_pt),
            space_after: HwpUnit::from_pt(after_pt),
            heading_kind: HeadingKind::Outline,
            heading_level: clamped - 1,
            keep_with_next: true,
            ..ParaShape::default()
        });
        self.current_section_mut()
            .paragraphs
            .push(Paragraph::styled_text(ps_id, cs_id, text));
        self
    }

    /// Appends a plain body paragraph.
    pub fn paragraph(mut self, text: impl Into<String>) -> Self {
        self.current_section_mut()
            .paragraphs
            .push(Paragraph::from_text(text));
        self
    }

    /// Appends a paragraph with custom typography and spacing via [`ParagraphStyle`].
    pub fn styled_paragraph(mut self, text: impl Into<String>, style: ParagraphStyle) -> Self {
        let cs_id = self.intern_char_shape(CharShape {
            base_size: HwpUnit::from_pt(style.font_size_pt),
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            text_color: style.color,
            ..CharShape::default()
        });
        let ps_id = self.intern_para_shape(ParaShape {
            alignment: style.alignment,
            space_before: HwpUnit::from_pt(style.space_before_pt),
            space_after: HwpUnit::from_pt(style.space_after_pt),
            line_spacing_value: style.line_spacing_percent,
            page_break_before: style.page_break_before,
            ..ParaShape::default()
        });
        let mut p = Paragraph::styled_text(ps_id, cs_id, text);
        p.page_break = style.page_break_before;
        self.current_section_mut().paragraphs.push(p);
        self
    }

    /// Appends a table built from header labels and body row iterables.
    /// Cells whose text begins with `'='` are automatically wired with a Hancom cell formula.
    pub fn table_from_rows<H, R, C>(
        mut self,
        headers: impl IntoIterator<Item = H>,
        rows: impl IntoIterator<Item = R>,
    ) -> Self
    where
        H: Into<String>,
        R: IntoIterator<Item = C>,
        C: Into<String>,
    {
        let header_vec: Vec<String> = headers.into_iter().map(Into::into).collect();
        let row_vecs: Vec<Vec<String>> = rows
            .into_iter()
            .map(|r| r.into_iter().map(Into::into).collect())
            .collect();

        let has_headers = !header_vec.is_empty();
        let col_count = header_vec
            .len()
            .max(row_vecs.iter().map(Vec::len).max().unwrap_or(0))
            .max(1);
        let total_rows = ((if has_headers { 1 } else { 0 }) + row_vecs.len()).max(1);

        let content_w = self.current_section_mut().page_def.content_width();
        let tbl_id = self.next_table_id;
        self.next_table_id += 1;

        let mut table = Table::new_grid(tbl_id, total_rows as u16, col_count as u16, content_w);
        let mut row_cursor = 0usize;

        if has_headers {
            for (c_idx, h_text) in header_vec.iter().enumerate() {
                if let Some(cell) = table.cell_mut(0, c_idx) {
                    cell.is_header = true;
                    cell.border_fill_id = 2;
                    cell.paragraphs = vec![Paragraph::from_text(h_text.clone())];
                }
            }
            row_cursor = 1;
        } else {
            // If no header row was provided, row 0 should be styled as a regular data row.
            for c_idx in 0..col_count {
                if let Some(cell) = table.cell_mut(0, c_idx) {
                    cell.is_header = false;
                    cell.border_fill_id = 1;
                }
            }
        }

        for r_vals in &row_vecs {
            for (c_idx, val) in r_vals.iter().enumerate() {
                if let Some(cell) = table.cell_mut(row_cursor, c_idx) {
                    cell.is_header = false;
                    cell.border_fill_id = 1;
                    if val.starts_with('=') {
                        cell.formula = Some(val.clone());
                    }
                    cell.paragraphs = vec![Paragraph::from_text(val.clone())];
                }
            }
            row_cursor += 1;
        }

        self.current_section_mut()
            .paragraphs
            .push(Paragraph::with_table(table));
        self
    }

    /// Appends a Hancom equation paragraph using HWP equation script syntax.
    pub fn equation(mut self, script: impl Into<String>) -> Self {
        self.current_section_mut()
            .paragraphs
            .push(Paragraph::with_equation(EquationObject::new(script)));
        self
    }

    /// Appends a paragraph containing a named click-here field initialized with `value`.
    pub fn field(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        let value = value.into();
        let para = Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::ClickHere,
                    instruction: format!("Enter {name}"),
                    name,
                    command: "clickhere".to_string(),
                    text: value,
                }),
            )],
            ..Paragraph::default()
        };
        self.current_section_mut().paragraphs.push(para);
        self
    }

    /// Appends a paragraph with a text label immediately followed by a named field.
    pub fn labeled_field(
        mut self,
        label: impl Into<String>,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        let name = name.into();
        let value = value.into();
        let para = Paragraph {
            runs: vec![
                Run::text(0, label),
                Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::ClickHere,
                        instruction: format!("Enter {name}"),
                        name,
                        command: "clickhere".to_string(),
                        text: value,
                    }),
                ),
            ],
            ..Paragraph::default()
        };
        self.current_section_mut().paragraphs.push(para);
        self
    }

    /// Appends an explicit page break paragraph.
    pub fn page_break(mut self) -> Self {
        self.current_section_mut().paragraphs.push(Paragraph {
            page_break: true,
            ..Paragraph::default()
        });
        self
    }

    /// Finalizes and returns the constructed [`Document`].
    pub fn build(mut self) -> Document {
        for sec in &mut self.doc.sections {
            if sec.paragraphs.is_empty() {
                sec.paragraphs.push(Paragraph::default());
            }
        }
        self.doc
    }

    /// Finalizes and wraps the constructed [`Document`] directly in a [`DocumentCore`].
    pub fn build_core(self) -> DocumentCore {
        DocumentCore::new(self.build())
    }

    fn current_section_mut(&mut self) -> &mut Section {
        if self.doc.sections.is_empty() {
            self.doc.sections.push(Section::new(0));
        }
        self.doc.sections.last_mut().expect("non-empty sections")
    }

    fn intern_char_shape(&mut self, mut candidate: CharShape) -> u16 {
        for existing in &self.doc.doc_info.char_shapes {
            candidate.id = existing.id;
            if *existing == candidate {
                return existing.id;
            }
        }
        self.doc.doc_info.push_char_shape(candidate)
    }

    fn intern_para_shape(&mut self, mut candidate: ParaShape) -> u16 {
        for existing in &self.doc.doc_info.para_shapes {
            candidate.id = existing.id;
            if *existing == candidate {
                return existing.id;
            }
        }
        self.doc.doc_info.push_para_shape(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validator::ValidationProfile;

    #[test]
    fn builder_constructs_valid_rich_document() {
        let core = DocumentBuilder::new()
            .title("Quarterly Plan")
            .author("Engineering")
            .header("Confidential Draft")
            .footer("Page Footer")
            .heading(1, "1. Executive Summary")
            .paragraph("Clean-room builder test paragraph.")
            .styled_paragraph(
                "Highlighted Notice",
                ParagraphStyle::new()
                    .font_size_pt(12.0)
                    .bold(true)
                    .italic(true)
                    .color(ColorRef::rgb(180, 30, 30))
                    .alignment(Alignment::Center),
            )
            .table_from_rows(
                ["Metric", "Value"],
                [["Users", "1200"], ["Total", "=SUM(ABOVE)"]],
            )
            .equation("a^2 + b^2 = c^2")
            .field("approver", "Alice")
            .build_core();

        let info = core.info();
        assert_eq!(info.title, "Quarterly Plan");
        assert_eq!(info.author, "Engineering");
        assert_eq!(info.table_count, 1);
        assert_eq!(info.equation_count, 1);
        assert_eq!(info.field_count, 1);
        assert_eq!(core.get_field_text("approver").as_deref(), Some("Alice"));

        let report = core.validate(&ValidationProfile::default_structural());
        assert!(
            report.valid,
            "builder doc must validate: {:?}",
            report.findings
        );
    }

    #[test]
    fn builder_deduplicates_identical_shapes() {
        let doc = DocumentBuilder::new()
            .heading(1, "First Heading")
            .heading(1, "Second Heading")
            .heading(1, "Third Heading")
            .build();
        // Default char_shape (0) + 1 deduplicated heading char_shape (1)
        assert_eq!(doc.doc_info.char_shapes.len(), 2);
        assert_eq!(doc.doc_info.para_shapes.len(), 2);
    }
}
