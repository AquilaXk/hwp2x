//! Unified Document Intermediate Representation (`model`).
//!
//! Covers document info (`DocInfo`, `CharShape`, `ParaShape`, `FontFace`), rich fills/borders,
//! section definitions (`Section`, `SectionDef`, `PageDef`), shapes & controls, tables,
//! paragraphs/runs, track changes, and lossless round-trip preservation ([`DocumentLossless`]).

#[allow(dead_code, unused_imports)]
pub(crate) mod cascade;
#[allow(dead_code, unused_imports)]
pub(crate) mod color;
#[allow(dead_code, unused_imports)]
pub(crate) mod controls;
#[allow(dead_code, unused_imports)]
pub(crate) mod diff_patch;
#[allow(dead_code, unused_imports)]
pub(crate) mod docinfo;
#[allow(dead_code, unused_imports)]
pub(crate) mod fills;
#[allow(dead_code, unused_imports)]
pub(crate) mod paragraph;
#[allow(dead_code, unused_imports)]
pub(crate) mod preservation;
#[allow(dead_code, unused_imports)]
pub(crate) mod section;
#[allow(dead_code, unused_imports)]
pub(crate) mod shapes;
#[allow(dead_code, unused_imports)]
pub(crate) mod table;
#[allow(dead_code, unused_imports)]
pub(crate) mod track_change;
#[allow(dead_code, unused_imports)]
pub(crate) mod units_ext;
#[allow(dead_code, unused_imports)]
pub(crate) mod visitor;

#[allow(unused_imports)]
pub(crate) use controls::*;
#[allow(unused_imports)]
pub(crate) use docinfo::*;
#[allow(unused_imports)]
pub(crate) use fills::*;
#[allow(unused_imports)]
pub(crate) use paragraph::*;
#[allow(unused_imports)]
pub(crate) use preservation::*;
#[allow(unused_imports)]
pub(crate) use section::*;
#[allow(unused_imports)]
pub(crate) use shapes::*;
#[allow(unused_imports)]
pub(crate) use table::*;
#[allow(unused_imports)]
pub(crate) use track_change::*;

pub use docinfo::{
    Alignment, BinDataItem, BorderEdge, BorderFill, BorderLineKind, BreakLatinWord,
    BreakNonLatinWord, BulletDef, CharShape, DocInfo, DocumentFormat, DocumentSummary,
    DocumentVersion, FontFace, FontMetricsHint, FontType, HeadingKind, HwpUnitCharProvenance,
    LineSpacingKind, NumberingDef, OutlineType, PanoseInfo, ParaShape, ParaVerticalAlign,
    ScriptGroup, ShadowType, StyleDef, SubstFont, SymMark, TabAlign, TabDef, TabStop,
    UnderlineKind,
};
pub use fills::BorderLineStyle;
pub use paragraph::{
    ChartKind, ChartObject, ChartSeries, EmfObject, EquationObject, FieldControl, FieldKind,
    FootnoteObject, InlineControl, LineSeg, Paragraph, PictureObject, Run, ShapeKind, ShapeObject,
    TextBoxObject,
};
pub use section::{
    ApplyPageTarget, ColumnDef, HeaderFooter, MasterPage, PageDef, Section, VerticalTextMode,
};
pub use table::{Table, TableCell, TablePageBreak, TableRow, TextWrapMode, VerticalAlign};

use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Unified Document Intermediate Representation (IR).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub format: DocumentFormat,
    pub version: DocumentVersion,
    pub summary: DocumentSummary,
    pub doc_info: DocInfo,
    pub sections: Vec<Section>,
    /// Populated when importing lossy/unsupported elements (e.g. HML preflight).
    #[serde(default)]
    pub unsupported_elements: Vec<String>,
}

impl Default for Document {
    fn default() -> Self {
        Self::new_blank()
    }
}

impl Document {
    pub fn new_blank() -> Self {
        let mut sec = Section::new(0);
        sec.paragraphs.push(Paragraph::default());
        Self {
            format: DocumentFormat::Synthetic,
            version: DocumentVersion::default(),
            summary: DocumentSummary::default(),
            doc_info: DocInfo::default(),
            sections: vec![sec],
            unsupported_elements: Vec::new(),
        }
    }

    /// Generates a rich showcase document exercising headings, fields, tables with formulas,
    /// equations, headers/footers, and multi-paragraph layout.
    pub fn sample_demo() -> Self {
        let mut doc = Self::new_blank();
        doc.summary.title = "hwp2x 데모 문서".to_string();
        doc.summary.author = "hwp2x".to_string();

        let title_cs = doc.doc_info.push_char_shape(CharShape {
            base_size: HwpUnit::from_pt(18.0),
            bold: true,
            text_color: ColorRef::rgb(22, 48, 92),
            ..CharShape::default()
        });
        let title_ps = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Center,
            space_after: HwpUnit::from_pt(10.0),
            ..ParaShape::default()
        });
        let body_ps = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Justify,
            space_after: HwpUnit::from_pt(6.0),
            line_spacing_value: 160,
            ..ParaShape::default()
        });

        let sec = &mut doc.sections[0];
        sec.headers.push(HeaderFooter {
            is_footer: false,
            target: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text("hwp2x — 기밀 아님 / 테스트 문서")],
        });
        sec.footers.push(HeaderFooter {
            is_footer: true,
            target: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text("Page Footer — HWP 5.0 / HWPX / HML")],
        });

        sec.paragraphs.clear();
        sec.paragraphs.push(Paragraph::styled_text(
            title_ps,
            title_cs,
            "공공 문서 표준 보고서",
        ));

        let mut field_para = Paragraph {
            para_shape_id: body_ps,
            ..Paragraph::default()
        };
        field_para.runs.push(Run::text(0, "작성자: "));
        field_para.runs.push(Run::control(
            0,
            InlineControl::Field(FieldControl {
                kind: FieldKind::ClickHere,
                name: "성명".to_string(),
                command: "clickhere".to_string(),
                instruction: "이름을 입력하세요".to_string(),
                text: "홍길동".to_string(),
            }),
        ));
        field_para.runs.push(Run::text(0, " / 부서: "));
        field_para.runs.push(Run::control(
            0,
            InlineControl::Field(FieldControl {
                kind: FieldKind::ClickHere,
                name: "부서".to_string(),
                command: "clickhere".to_string(),
                instruction: "부서를 입력하세요".to_string(),
                text: "플랫폼개발팀".to_string(),
            }),
        ));
        sec.paragraphs.push(field_para);

        sec.paragraphs.push(Paragraph::styled_text(
            body_ps,
            0,
            "본 문서는 순수 Rust 엔진으로 생성된 HWP 5.0 / HWPX / HML 호환 문서이며, 표 수식 계산, 수식 조판, 페이지 분할 및 SVG/PDF 렌더링을 검증합니다.",
        ));

        let content_w = sec.page_def.content_width();
        let mut table = Table::new_grid(1, 4, 3, content_w);
        if let Some(c) = table.cell_mut(0, 0) {
            c.paragraphs = vec![Paragraph::from_text("항목")];
        }
        if let Some(c) = table.cell_mut(0, 1) {
            c.paragraphs = vec![Paragraph::from_text("수량")];
        }
        if let Some(c) = table.cell_mut(0, 2) {
            c.paragraphs = vec![Paragraph::from_text("금액(원)")];
        }
        if let Some(c) = table.cell_mut(1, 0) {
            c.paragraphs = vec![Paragraph::from_text("서버 라이선스")];
        }
        if let Some(c) = table.cell_mut(1, 1) {
            c.paragraphs = vec![Paragraph::from_text("2")];
        }
        if let Some(c) = table.cell_mut(1, 2) {
            c.paragraphs = vec![Paragraph::from_text("150000")];
        }
        if let Some(c) = table.cell_mut(2, 0) {
            c.paragraphs = vec![Paragraph::from_text("기술 지원")];
        }
        if let Some(c) = table.cell_mut(2, 1) {
            c.paragraphs = vec![Paragraph::from_text("3")];
        }
        if let Some(c) = table.cell_mut(2, 2) {
            c.paragraphs = vec![Paragraph::from_text("250000")];
        }
        if let Some(c) = table.cell_mut(3, 0) {
            c.paragraphs = vec![Paragraph::from_text("합계")];
        }
        if let Some(c) = table.cell_mut(3, 1) {
            c.formula = Some("=SUM(ABOVE)".to_string());
            c.paragraphs = vec![Paragraph::from_text("5")];
        }
        if let Some(c) = table.cell_mut(3, 2) {
            c.formula = Some("=SUM(ABOVE)".to_string());
            c.paragraphs = vec![Paragraph::from_text("400000")];
        }
        sec.paragraphs.push(Paragraph::with_table(table));

        sec.paragraphs
            .push(Paragraph::with_equation(EquationObject::new(
                "x = {-b +- sqrt{b^2 - 4ac}} over {2a}",
            )));

        doc
    }
}

/// Complete lossless document envelope pairing canonical `Document` with full HWP 5.0 / HWPX / HML / HWP 3.x
/// extension metadata, section furniture, paragraph extensions, rich tables, provenance, and unknown-payload retention.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentLossless {
    pub document: Document,
    pub(crate) file_header: FileHeader,
    pub(crate) doc_properties: DocProperties,
    pub(crate) summary_info: SummaryInformation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) preview: Option<Preview>,
    pub(crate) doc_info_ext: DocInfoExt,
    /// Per-section rich `SectionDef` keyed by 0-based section index.
    #[serde(default)]
    pub(crate) section_defs: BTreeMap<usize, SectionDef>,
    /// Per-paragraph lossless extensions keyed by `(section_idx, para_idx)`.
    #[serde(default)]
    pub(crate) paragraph_exts: BTreeMap<(usize, usize), ParagraphExt>,
    /// Rich table extensions keyed by `Table.id`.
    #[serde(default)]
    pub(crate) rich_tables: BTreeMap<u32, RichTable>,
    pub(crate) provenance: SourceProvenance,
    pub(crate) preservation: UnknownPreservation,
}

impl DocumentLossless {
    pub fn from_document(document: Document) -> Self {
        let summary_info = SummaryInformation::from(&document.summary);
        let original_format = SourceFormat::from(document.format);
        let version = document.version;
        let doc_properties = DocProperties {
            section_count: document.sections.len().max(1) as u16,
            ..DocProperties::default()
        };
        let mut doc_info_ext = DocInfoExt {
            fonts_by_script: ScriptFontTable::from_flat(&document.doc_info.fonts),
            rich_border_fills: document
                .doc_info
                .border_fills
                .iter()
                .map(RichBorderFill::from)
                .collect(),
            rich_tab_defs: document
                .doc_info
                .tab_defs
                .iter()
                .map(RichTabDef::from)
                .collect(),
            rich_numberings: document
                .doc_info
                .numberings
                .iter()
                .map(RichNumberingDef::from)
                .collect(),
            rich_bullets: document
                .doc_info
                .bullets
                .iter()
                .map(RichBulletDef::from)
                .collect(),
            rich_styles: document
                .doc_info
                .styles
                .iter()
                .map(RichStyleDef::from)
                .collect(),
            ..DocInfoExt::default()
        };
        doc_info_ext.fonts_by_script.buckets[0] = document.doc_info.fonts.clone();

        let mut section_defs = BTreeMap::new();
        for (idx, sec) in document.sections.iter().enumerate() {
            let def = SectionDef {
                page_def: RichPageDef {
                    page: sec.page_def,
                    ..RichPageDef::default()
                },
                col_def: ColDef::from(sec.column_def),
                text_direction: sec.vertical_mode,
                headers: sec.headers.iter().map(RichHeaderFooter::from).collect(),
                footers: sec.footers.iter().map(RichHeaderFooter::from).collect(),
                ..SectionDef::default()
            };
            section_defs.insert(idx, def);
        }

        Self {
            document,
            file_header: FileHeader {
                version,
                ..FileHeader::default()
            },
            doc_properties,
            summary_info,
            preview: None,
            doc_info_ext,
            section_defs,
            paragraph_exts: BTreeMap::new(),
            rich_tables: BTreeMap::new(),
            provenance: SourceProvenance {
                original_format,
                container_lineage: vec![original_format],
                originating_version: Some(version),
                layout_compatibility: None,
            },
            preservation: UnknownPreservation::default(),
        }
    }

    /// Borrow the underlying canonical [`Document`].
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Mutably borrow the underlying canonical [`Document`].
    pub fn document_mut(&mut self) -> &mut Document {
        &mut self.document
    }

    /// Attach a top-centered Ruby/Dutmal annotation to a paragraph in the lossless envelope.
    pub fn attach_ruby_annotation(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        main_text: impl Into<String>,
        ruby_text: impl Into<String>,
    ) {
        let ext = self
            .paragraph_exts
            .entry((section_idx, para_idx))
            .or_default();
        ext.rich_controls.push(RichInlineControl::Ruby(RubyText {
            main_text: main_text.into(),
            ruby_text: ruby_text.into(),
            pos_type: RubyPosition::Top,
            align: RubyAlign::Center,
            sz_ratio: 50,
            option: 0,
            style_id_ref: None,
        }));
    }
}

#[cfg(test)]
mod tests;
