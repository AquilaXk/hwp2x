//! HWP 3.x binary header, summary, info blocks, font/style tables,
//! `ParaHeader`, `ParaShape`, `LineSeg`, `CharShape`, and trailing Additional Info Blocks.

use crate::model::{
    Alignment, BinDataBytes, BinDataCompression, BinDataItem, BinDataStatus, BinDataType,
    BorderEdge, BorderFill, BorderLineKind, BorderLineStyle, CharShape, ColDef, ColumnDef, DocInfo,
    DocInfoExt, DocProperties, DocumentSummary, FileHeader, FontFace, HeadingKind, LineSeg,
    LineSpacingKind, OutlineType, PageDef, ParaShape, RawRecord, RichBinDataItem, RichBorderEdge,
    RichBorderFill, RichStyleDef, RichTabDef, RichTabStop, ScriptGroup, Section, SectionDef,
    SectionStartNumbers, ShadowType, SolidFill, StyleDef, StyleKind, SummaryInformation, TabAlign,
    TabDef, UnderlineKind, UnknownPreservation,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use std::collections::BTreeMap;
use std::io::Cursor;

use super::johab::{decode_hnchar_field, decode_kssm_str};

pub const DOC_INFO_LEN: usize = 128;
pub const SUMMARY_INFO_LEN: usize = 1008;
pub const PARA_HEADER_LEN: usize = 43;
pub const PARA_SHAPE_LEN: usize = 187;
pub const CHAR_SHAPE_LEN: usize = 31;
pub const LINE_SEG_LEN: usize = 14;
pub const STYLE_ENTRY_LEN: usize = 238;
pub const FONT_ENTRY_LEN: usize = 40;

/// 1 HWP 3.00 unit = 1/1800 inch = 4 HWP 5.0 HWPUNITs (1/7200 inch).
pub const HWP3_UNIT_TO_HWPUNIT: i32 = 4;

#[inline]
pub fn read_u16_le(slice: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([slice[off], slice[off + 1]])
}

#[inline]
pub fn read_i16_le(slice: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([slice[off], slice[off + 1]])
}

#[inline]
pub fn read_u32_le(slice: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([slice[off], slice[off + 1], slice[off + 2], slice[off + 3]])
}

/// Page setup fields decoded from the 128-byte HWP 3.00 DocInfo header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hwp3PageSetup {
    pub paper_kind: u8,
    pub landscape: bool,
    pub paper_height_hwp3: u16,
    pub paper_width_hwp3: u16,
    pub margin_top_hwp3: u16,
    pub margin_bottom_hwp3: u16,
    pub margin_left_hwp3: u16,
    pub margin_right_hwp3: u16,
    pub margin_header_hwp3: u16,
    pub margin_footer_hwp3: u16,
    pub gutter_hwp3: u16,
}

impl Hwp3PageSetup {
    /// Parse page dimensions, margins, and orientation from the 128-byte DocInfo header.
    pub fn from_doc_info(doc_info: &[u8]) -> Option<Self> {
        if doc_info.len() < 24 {
            return None;
        }
        let paper_kind = doc_info[4];
        let landscape = doc_info[5] != 0;
        let paper_height_hwp3 = read_u16_le(doc_info, 6);
        let paper_width_hwp3 = read_u16_le(doc_info, 8);
        let margin_top_hwp3 = read_u16_le(doc_info, 10);
        let margin_bottom_hwp3 = read_u16_le(doc_info, 12);
        let margin_left_hwp3 = read_u16_le(doc_info, 14);
        let margin_right_hwp3 = read_u16_le(doc_info, 16);
        let margin_header_hwp3 = read_u16_le(doc_info, 18);
        let margin_footer_hwp3 = read_u16_le(doc_info, 20);
        let gutter_hwp3 = read_u16_le(doc_info, 22);

        if paper_width_hwp3 == 0 && paper_height_hwp3 == 0 {
            return None;
        }
        Some(Self {
            paper_kind,
            landscape,
            paper_height_hwp3,
            paper_width_hwp3,
            margin_top_hwp3,
            margin_bottom_hwp3,
            margin_left_hwp3,
            margin_right_hwp3,
            margin_header_hwp3,
            margin_footer_hwp3,
            gutter_hwp3,
        })
    }

    pub fn to_page_def(self) -> PageDef {
        let mut def = PageDef::default();
        if self.paper_width_hwp3 > 0 {
            def.width = HwpUnit::new(i32::from(self.paper_width_hwp3) * HWP3_UNIT_TO_HWPUNIT);
        }
        if self.paper_height_hwp3 > 0 {
            def.height = HwpUnit::new(i32::from(self.paper_height_hwp3) * HWP3_UNIT_TO_HWPUNIT);
        }
        def.landscape = self.landscape;
        def.margins = Margins {
            left: HwpUnit::new(i32::from(self.margin_left_hwp3) * HWP3_UNIT_TO_HWPUNIT),
            right: HwpUnit::new(i32::from(self.margin_right_hwp3) * HWP3_UNIT_TO_HWPUNIT),
            top: HwpUnit::new(i32::from(self.margin_top_hwp3) * HWP3_UNIT_TO_HWPUNIT),
            bottom: HwpUnit::new(i32::from(self.margin_bottom_hwp3) * HWP3_UNIT_TO_HWPUNIT),
        };
        def.header_margin = HwpUnit::new(i32::from(self.margin_header_hwp3) * HWP3_UNIT_TO_HWPUNIT);
        def.footer_margin = HwpUnit::new(i32::from(self.margin_footer_hwp3) * HWP3_UNIT_TO_HWPUNIT);
        def.gutter = HwpUnit::new(i32::from(self.gutter_hwp3) * HWP3_UNIT_TO_HWPUNIT);
        def
    }
}

/// Complete decoded 128-byte HWP 3.x Document Information block.
#[derive(Debug, Clone)]
pub struct Hwp3DocInfoHeader {
    pub cursor_line: u16,
    pub cursor_col: u16,
    pub page_setup: Option<Hwp3PageSetup>,
    pub column_count: u16,
    pub column_gap_hwp3: u16,
    pub annotation: String,
    pub encryption_mode: u16,
    pub page_start_num: u16,
    pub footnote_start_num: u16,
    pub endnote_start_num: u16,
    pub picture_start_num: u16,
    pub table_start_num: u16,
    pub equation_start_num: u16,
    pub footnote_options: u16,
    pub border_margins_hwp3: [u16; 4],
    pub compressed: bool,
    pub sub_revision: u8,
    pub info_block_len: usize,
    pub raw_bytes: Vec<u8>,
}

impl Hwp3DocInfoHeader {
    pub fn parse(doc_info: &[u8]) -> Option<Self> {
        if doc_info.len() < DOC_INFO_LEN {
            return None;
        }
        let cursor_line = read_u16_le(doc_info, 0);
        let cursor_col = read_u16_le(doc_info, 2);
        let page_setup = Hwp3PageSetup::from_doc_info(doc_info);

        // Columns & gap: offset +30 (u16 col count if 1..=16), +32 (gap in HWP3 units)
        let raw_cols = read_u16_le(doc_info, 30);
        let column_count = if (1..=16).contains(&raw_cols) {
            raw_cols
        } else {
            1
        };
        let column_gap_hwp3 = read_u16_le(doc_info, 32);

        // 24-byte document annotation / memo at offset +72..96
        let annotation = decode_kssm_str(&doc_info[72..96]);

        let encryption_mode = read_u16_le(doc_info, 96);
        let page_start_num = read_u16_le(doc_info, 98).max(1);
        let footnote_start_num = read_u16_le(doc_info, 100).max(1);
        let footnote_options = read_u16_le(doc_info, 102);

        let border_margins_hwp3 = [
            read_u16_le(doc_info, 112),
            read_u16_le(doc_info, 114),
            read_u16_le(doc_info, 116),
            read_u16_le(doc_info, 118),
        ];

        let compressed = doc_info[124] != 0;
        let sub_revision = doc_info[125];
        let info_block_len = usize::from(read_u16_le(doc_info, 126));

        Some(Self {
            cursor_line,
            cursor_col,
            page_setup,
            column_count,
            column_gap_hwp3,
            annotation,
            encryption_mode,
            page_start_num,
            footnote_start_num,
            endnote_start_num: footnote_start_num,
            picture_start_num: 1,
            table_start_num: 1,
            equation_start_num: 1,
            footnote_options,
            border_margins_hwp3,
            compressed,
            sub_revision,
            info_block_len,
            raw_bytes: doc_info[..DOC_INFO_LEN].to_vec(),
        })
    }

    pub fn to_file_header(&self) -> FileHeader {
        let mut fh = FileHeader {
            version: crate::model::DocumentVersion {
                major: 3,
                minor: 0,
                build: 0,
                revision: self.sub_revision,
            },
            encrypt_version: u32::from(self.encryption_mode),
            raw_data: Some(self.raw_bytes.clone()),
            ..FileHeader::default()
        };
        fh.set_flag(FileHeader::FLAG_COMPRESSED, self.compressed);
        fh.set_flag(FileHeader::FLAG_ENCRYPTED, self.encryption_mode != 0);
        fh
    }

    pub fn to_doc_properties(&self) -> DocProperties {
        DocProperties {
            section_count: 1,
            page_start_num: self.page_start_num,
            footnote_start_num: self.footnote_start_num,
            endnote_start_num: self.endnote_start_num,
            picture_start_num: self.picture_start_num,
            table_start_num: self.table_start_num,
            equation_start_num: self.equation_start_num,
            caret_list_id: 0,
            caret_para_id: u32::from(self.cursor_line),
            caret_char_pos: u32::from(self.cursor_col),
            raw_data: Some(self.raw_bytes.clone()),
        }
    }

    pub fn apply_to_section(&self, sec: &mut Section, sec_def: &mut SectionDef) {
        let page_def = self
            .page_setup
            .map(Hwp3PageSetup::to_page_def)
            .unwrap_or_default();
        sec.page_def = page_def;
        sec_def.page_def.page = page_def;

        if self.column_count > 1 || self.column_gap_hwp3 > 0 {
            let gap = if self.column_gap_hwp3 > 0 {
                HwpUnit::new(i32::from(self.column_gap_hwp3) * HWP3_UNIT_TO_HWPUNIT)
            } else {
                HwpUnit::from_mm(8.0)
            };
            sec.column_def = ColumnDef {
                count: self.column_count,
                gap,
                same_width: true,
                separator_line: false,
            };
            sec_def.col_def = ColDef::from(sec.column_def);
            sec_def.column_spacing = gap;
        }

        sec_def.start_numbers = SectionStartNumbers {
            page: self.page_start_num,
            picture: self.picture_start_num,
            table: self.table_start_num,
            equation: self.equation_start_num,
        };
        sec_def.footnote_shape.start_number = self.footnote_start_num;
        sec_def.endnote_shape.start_number = self.endnote_start_num;
    }
}

/// Parse the 1008-byte HWP 3.x Document Summary (9 fields × 56 `hnchar`s = 112 bytes each).
pub fn parse_document_summary(sum_slice: &[u8]) -> (DocumentSummary, SummaryInformation) {
    if sum_slice.len() < SUMMARY_INFO_LEN {
        return (DocumentSummary::default(), SummaryInformation::default());
    }
    let title = decode_hnchar_field(&sum_slice[0..112]);
    let subject = decode_hnchar_field(&sum_slice[112..224]);
    let author = decode_hnchar_field(&sum_slice[224..336]);
    let date = decode_hnchar_field(&sum_slice[336..448]);
    let kw1 = decode_hnchar_field(&sum_slice[448..560]);
    let kw2 = decode_hnchar_field(&sum_slice[560..672]);
    let keywords = match (kw1.is_empty(), kw2.is_empty()) {
        (false, false) => format!("{kw1}, {kw2}"),
        (false, true) => kw1,
        (true, false) => kw2,
        (true, true) => String::new(),
    };
    let c1 = decode_hnchar_field(&sum_slice[672..784]);
    let c2 = decode_hnchar_field(&sum_slice[784..896]);
    let c3 = decode_hnchar_field(&sum_slice[896..1008]);
    let comments = [c1, c2, c3]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    let legacy = DocumentSummary {
        title: title.clone(),
        author: author.clone(),
        subject: subject.clone(),
        keywords: keywords.clone(),
        created: date.clone(),
        modified: String::new(),
    };
    let rich = SummaryInformation {
        title,
        subject,
        author,
        date: date.clone(),
        keywords,
        comments,
        last_saved_by: String::new(),
        created: date,
        modified: String::new(),
        revision: String::new(),
        raw_ole_props: None,
    };
    (legacy, rich)
}

/// Decoded bookmark entry from HWP 3.x pre-body Info Block `id == 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hwp3BookmarkEntry {
    pub name: String,
    pub flags: [u8; 6],
}

/// Parsed pre-body optional Info Block summary.
#[derive(Debug, Clone, Default)]
pub struct ParsedPreBodyInfoBlocks {
    pub bookmarks: Vec<Hwp3BookmarkEntry>,
    pub raw_blocks: Vec<RawRecord>,
}

/// Parse optional pre-body Info Block (`id: u16, len: u16, data: [u8; len]`).
pub fn parse_pre_body_info_blocks(slice: &[u8]) -> ParsedPreBodyInfoBlocks {
    let mut out = ParsedPreBodyInfoBlocks::default();
    let mut pos = 0usize;
    while pos + 4 <= slice.len() {
        let block_id = read_u16_le(slice, pos);
        let block_len = usize::from(read_u16_le(slice, pos + 2));
        pos += 4;
        if pos.saturating_add(block_len) > slice.len() {
            // Preserve truncated tail if any
            if pos < slice.len() {
                out.raw_blocks.push(RawRecord::new(
                    0x3000 | (block_id & 0x0FFF),
                    0,
                    slice[pos..].to_vec(),
                ));
            }
            break;
        }
        let payload = &slice[pos..pos + block_len];
        pos += block_len;

        if block_id == 1 {
            // Bookmark table: 38-byte entries (32B = 16 hnchars name + 6B metadata)
            for chunk in payload.as_chunks::<38>().0 {
                let name = decode_hnchar_field(&chunk[0..32]);
                let mut flags = [0u8; 6];
                flags.copy_from_slice(&chunk[32..38]);
                if !name.is_empty() {
                    out.bookmarks.push(Hwp3BookmarkEntry { name, flags });
                }
            }
        }

        // Preserve every pre-body info block losslessly (id=1 bookmarks, id=2 printer, id=3 hypertext, id=4 outline, unknown)
        out.raw_blocks.push(RawRecord::new(
            0x3000 | (block_id & 0x0FFF),
            0,
            payload.to_vec(),
        ));
    }
    out
}

/// Parse all 7 script font name tables from the start of a structured HWP 3.x body stream.
///
/// Updates `pos` on success and populates both `doc_info.fonts` and `doc_info_ext.fonts_by_script`.
pub fn parse_font_tables(
    body: &[u8],
    pos: &mut usize,
    doc_info: &mut DocInfo,
    doc_info_ext: &mut DocInfoExt,
) -> Option<()> {
    let mut cursor = *pos;
    let mut buckets: [Vec<FontFace>; 7] = Default::default();

    for script in ScriptGroup::ALL {
        if cursor + 2 > body.len() {
            return None;
        }
        let count = usize::from(read_u16_le(body, cursor));
        cursor += 2;
        if count > 512 {
            return None;
        }
        let bytes_needed = count.checked_mul(FONT_ENTRY_LEN)?;
        if cursor.checked_add(bytes_needed)? > body.len() {
            return None;
        }
        let bucket = &mut buckets[script.index()];
        for i in 0..count {
            let entry = &body[cursor + i * FONT_ENTRY_LEN..cursor + (i + 1) * FONT_ENTRY_LEN];
            let name = decode_kssm_str(entry);
            let mut face = FontFace::new(
                i as u16,
                if name.is_empty() {
                    format!("HWP3Font{i}")
                } else {
                    name
                },
            )
            .with_script(script);
            face.raw_data = Some(entry.to_vec());
            bucket.push(face);
        }
        cursor += bytes_needed;
    }

    // Populate DocInfoExt.fonts_by_script with all 7 buckets
    for script in ScriptGroup::ALL {
        doc_info_ext.fonts_by_script.buckets[script.index()] = buckets[script.index()].clone();
    }

    // Populate legacy DocInfo.fonts from Hangul bucket (or first non-empty bucket)
    if let Some(primary) = buckets.iter().find(|b| !b.is_empty()) {
        doc_info.fonts = primary.clone();
    }

    *pos = cursor;
    Some(())
}

/// Parse the HWP 3.x Style Table (`count: u16` × 238 bytes: 20B name + 31B CharShape + 187B ParaShape).
pub fn parse_style_table(
    body: &[u8],
    pos: &mut usize,
    doc_info: &mut DocInfo,
    doc_info_ext: &mut DocInfoExt,
) -> Option<()> {
    if *pos + 2 > body.len() {
        return None;
    }
    let style_count = usize::from(read_u16_le(body, *pos));
    let cursor = *pos + 2;
    if style_count > 512 {
        return None;
    }
    let style_bytes = style_count.checked_mul(STYLE_ENTRY_LEN)?;
    if cursor.checked_add(style_bytes)? > body.len() {
        return None;
    }

    if style_count > 0 {
        doc_info.styles.clear();
        doc_info_ext.rich_styles.clear();
    }

    for idx in 0..style_count {
        let entry = &body[cursor + idx * STYLE_ENTRY_LEN..cursor + (idx + 1) * STYLE_ENTRY_LEN];
        let name = decode_kssm_str(&entry[0..20]);
        let cs_raw = Hwp3CharShapeRaw::parse(&entry[20..20 + CHAR_SHAPE_LEN]);
        let cs_id = intern_char_shape(doc_info, cs_raw);
        let ps = parse_hwp3_para_shape(
            &entry[20 + CHAR_SHAPE_LEN..STYLE_ENTRY_LEN],
            doc_info,
            doc_info_ext,
        );
        let ps_id = intern_para_shape(doc_info, ps);

        let local_name = if name.is_empty() {
            format!("Style{idx}")
        } else {
            name
        };
        let style_id = idx as u16;
        doc_info.styles.push(StyleDef {
            id: style_id,
            name: local_name.clone(),
            english_name: String::new(),
            para_shape_id: ps_id,
            char_shape_id: cs_id,
        });
        doc_info_ext.rich_styles.push(RichStyleDef {
            id: style_id,
            local_name,
            english_name: String::new(),
            kind: StyleKind::Para,
            next_style_id: idx as u8,
            lang_id: 1042,
            para_shape_id: ps_id,
            char_shape_id: cs_id,
            lock_form: false,
            raw_data: Some(entry.to_vec()),
        });
    }

    *pos = cursor + style_bytes;
    Some(())
}

/// Complete 31-byte HWP 3.x `CharShape` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hwp3CharShapeRaw {
    pub size_hwp3: u16,
    pub font_ids: [u16; 7],
    pub ratios: [u8; 7],
    pub spacings: [i8; 7],
    pub shade_color_idx: u8,
    pub text_color_idx: u8,
    pub shade_percent: u8,
    pub attr: u8,
    pub strikeout: bool,
    pub raw_bytes: Option<[u8; CHAR_SHAPE_LEN]>,
}

impl Default for Hwp3CharShapeRaw {
    fn default() -> Self {
        Self {
            size_hwp3: 250, // 10pt in 1/1800 inch
            font_ids: [0; 7],
            ratios: [100; 7],
            spacings: [0; 7],
            shade_color_idx: 0,
            text_color_idx: 0,
            shade_percent: 0,
            attr: 0,
            strikeout: false,
            raw_bytes: None,
        }
    }
}

impl Hwp3CharShapeRaw {
    pub fn parse(bytes: &[u8]) -> Self {
        if bytes.len() < CHAR_SHAPE_LEN {
            return Self::default();
        }
        let size_raw = read_u16_le(bytes, 0);
        let size_hwp3 = if (25..=10_000).contains(&size_raw) {
            size_raw
        } else {
            250
        };
        let mut font_ids = [0u16; 7];
        let mut ratios = [100u8; 7];
        let mut spacings = [0i8; 7];
        for i in 0..7 {
            font_ids[i] = u16::from(bytes[2 + i]);
            let r = bytes[9 + i];
            ratios[i] = if (50..=200).contains(&r) { r } else { 100 };
            spacings[i] = (bytes[16 + i] as i8).clamp(-50, 50);
        }
        let shade_color_idx = bytes[23];
        let text_color_idx = bytes[24];
        let shade_percent = bytes[25];
        let attr = bytes[26];
        // Extended attribute byte at +27 (bit 0 = strikeout in extended HWP 3.00 / 97)
        let strikeout = (bytes[27] & 0x01) != 0;

        let mut raw = [0u8; CHAR_SHAPE_LEN];
        raw.copy_from_slice(&bytes[..CHAR_SHAPE_LEN]);

        Self {
            size_hwp3,
            font_ids,
            ratios,
            spacings,
            shade_color_idx,
            text_color_idx,
            shade_percent,
            attr,
            strikeout,
            raw_bytes: Some(raw),
        }
    }

    pub fn from_minimal_hint(size_hwp3: u16, attr_word: u16) -> Self {
        Self {
            size_hwp3: if size_hwp3 > 0 { size_hwp3 } else { 250 },
            text_color_idx: ((attr_word >> 8) & 0x07) as u8,
            attr: (attr_word & 0xFF) as u8,
            ..Self::default()
        }
    }

    pub fn to_char_shape(&self) -> CharShape {
        let italic = (self.attr & 0x01) != 0;
        let bold = (self.attr & 0x02) != 0;
        let underline_flag = (self.attr & 0x04) != 0;
        let outline_flag = (self.attr & 0x08) != 0;
        let shadow_flag = (self.attr & 0x10) != 0;
        let emboss_flag = (self.attr & 0x20) != 0;
        let superscript = (self.attr & 0x40) != 0;
        let subscript = (self.attr & 0x80) != 0;

        let text_color = hwp3_palette_color(self.text_color_idx);
        let shade_color = if self.shade_percent > 0 {
            Some(blend_shade_color(
                hwp3_palette_color(self.shade_color_idx),
                self.shade_percent,
            ))
        } else {
            None
        };

        let mut cs = CharShape {
            font_ids: self.font_ids,
            base_size: HwpUnit::new(i32::from(self.size_hwp3) * HWP3_UNIT_TO_HWPUNIT),
            bold,
            italic,
            underline: if underline_flag {
                UnderlineKind::Bottom
            } else {
                UnderlineKind::None
            },
            underline_shape: if underline_flag {
                BorderLineStyle::Solid
            } else {
                BorderLineStyle::None
            },
            underline_color: text_color,
            strikeout: self.strikeout,
            strikeout_shape: if self.strikeout {
                BorderLineStyle::Solid
            } else {
                BorderLineStyle::None
            },
            strikeout_color: text_color,
            outline: outline_flag,
            outline_type: if outline_flag {
                OutlineType::Solid
            } else {
                OutlineType::None
            },
            shadow: shadow_flag,
            shadow_type: if shadow_flag {
                ShadowType::Discontinuous
            } else {
                ShadowType::None
            },
            emboss: emboss_flag,
            superscript,
            subscript,
            text_color,
            shade_color,
            ratio_percent: u16::from(self.ratios[0]),
            spacing_percent: i16::from(self.spacings[0]),
            ratios: self.ratios,
            spacings: self.spacings,
            raw_data: self.raw_bytes.map(|b| b.to_vec()),
            ..CharShape::default()
        };
        cs.raw_attr = cs.encode_hwp5_attr();
        cs
    }
}

/// Map HWP 3.x 8-entry palette index (`0..=7`) to RGB `ColorRef`.
pub const fn hwp3_palette_color(idx: u8) -> ColorRef {
    match idx & 0x07 {
        1 => ColorRef::rgb(0, 0, 200),
        2 => ColorRef::rgb(0, 140, 0),
        3 => ColorRef::rgb(0, 140, 140),
        4 => ColorRef::rgb(200, 0, 0),
        5 => ColorRef::rgb(160, 0, 160),
        6 => ColorRef::rgb(180, 140, 0),
        7 => ColorRef::WHITE,
        _ => ColorRef::BLACK,
    }
}

fn blend_shade_color(base: ColorRef, percent: u8) -> ColorRef {
    let pct = f32::from(percent.min(100)) / 100.0;
    let blend = |c: u8| -> u8 {
        ((1.0 - pct) * 255.0 + pct * f32::from(c))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    ColorRef::rgb(blend(base.r), blend(base.g), blend(base.b))
}

pub fn intern_char_shape(doc_info: &mut DocInfo, raw: Hwp3CharShapeRaw) -> u16 {
    let target = raw.to_char_shape();
    for cs in &doc_info.char_shapes {
        if cs.base_size == target.base_size
            && cs.font_ids == target.font_ids
            && cs.ratios == target.ratios
            && cs.spacings == target.spacings
            && cs.bold == target.bold
            && cs.italic == target.italic
            && cs.underline == target.underline
            && cs.strikeout == target.strikeout
            && cs.outline == target.outline
            && cs.shadow == target.shadow
            && cs.emboss == target.emboss
            && cs.superscript == target.superscript
            && cs.subscript == target.subscript
            && cs.text_color == target.text_color
            && cs.shade_color == target.shade_color
        {
            return cs.id;
        }
    }
    doc_info.push_char_shape(target)
}

/// Parse a 187-byte HWP 3.x `ParaShape` record into canonical `ParaShape` (and register any
/// non-default tab stops or paragraph border/shading in `doc_info` / `doc_info_ext`).
pub fn parse_hwp3_para_shape(
    bytes: &[u8],
    doc_info: &mut DocInfo,
    doc_info_ext: &mut DocInfoExt,
) -> ParaShape {
    if bytes.len() < PARA_SHAPE_LEN {
        return ParaShape::default();
    }

    let left_margin = HwpUnit::new(i32::from(read_u16_le(bytes, 0)) * HWP3_UNIT_TO_HWPUNIT);
    let right_margin = HwpUnit::new(i32::from(read_u16_le(bytes, 2)) * HWP3_UNIT_TO_HWPUNIT);
    let indent = HwpUnit::new(i32::from(read_i16_le(bytes, 4)) * HWP3_UNIT_TO_HWPUNIT);
    let raw_ls = read_u16_le(bytes, 6);
    let line_spacing_value = if raw_ls == 0 {
        160
    } else {
        i32::from(raw_ls).clamp(50, 500)
    };
    let space_after = HwpUnit::new(i32::from(read_u16_le(bytes, 8)) * HWP3_UNIT_TO_HWPUNIT);
    let condense = bytes[10].min(75);

    // Alignment byte at +11:
    // 0 = Justify, 1 = Left, 2 = Right, 3 = Center, 4 = Distribute, 5 = DistributeSpace, 6 = Justify (mixed)
    let alignment = match bytes[11] {
        1 => Alignment::Left,
        2 => Alignment::Right,
        3 => Alignment::Center,
        4 => Alignment::Distribute,
        5 => Alignment::DistributeSpace,
        _ => Alignment::Justify,
    };

    // Tab stops at +12..172 (up to 40 × 4-byte entries: type(u8), leader(u8), pos(u16))
    let mut tab_stops = Vec::new();
    for i in 0..40 {
        let base = 12 + i * 4;
        let t_type = bytes[base];
        let t_leader = bytes[base + 1];
        let t_pos = read_u16_le(bytes, base + 2);
        if t_pos == 0 {
            continue;
        }
        // Only register non-default explicit tab stops when type/leader is non-zero or stops are sparse
        let align = match t_type & 0x03 {
            1 => TabAlign::Right,
            2 => TabAlign::Center,
            3 => TabAlign::Decimal,
            _ => TabAlign::Left,
        };
        let leader = match t_leader {
            1 => BorderLineStyle::Dot,
            2 => BorderLineStyle::Dash,
            3 => BorderLineStyle::Solid,
            _ => BorderLineStyle::None,
        };
        tab_stops.push(RichTabStop {
            position: HwpUnit::new(i32::from(t_pos) * HWP3_UNIT_TO_HWPUNIT),
            align,
            leader,
        });
    }
    let tab_def_id = if !tab_stops.is_empty() && tab_stops.len() < 32 {
        intern_tab_def(doc_info, doc_info_ext, tab_stops)
    } else {
        0
    };

    // Tail metadata (+172..187):
    // +172: column_count, +173: shade_pct, +174: flags (border/keep/widow), +175: outline/heading
    // +176..178: column_gap, +183..185: space_before
    let shade_pct = bytes[173];
    let para_flags = bytes[174];
    let has_border = (para_flags & 0x01) != 0;
    let keep_with_next = (para_flags & 0x02) != 0;
    let keep_lines_together = (para_flags & 0x04) != 0;
    let widow_orphan = (para_flags & 0x08) != 0;
    let page_break_before = (para_flags & 0x10) != 0;

    let heading_byte = bytes[175];
    let (heading_kind, heading_level) = if heading_byte > 0 && heading_byte <= 7 {
        (HeadingKind::Outline, heading_byte - 1)
    } else {
        (HeadingKind::None, 0)
    };

    let space_before = HwpUnit::new(i32::from(read_u16_le(bytes, 183)) * HWP3_UNIT_TO_HWPUNIT);

    let border_fill_id = if has_border || shade_pct > 0 {
        let bg = if shade_pct > 0 {
            Some(blend_shade_color(ColorRef::BLACK, shade_pct))
        } else {
            None
        };
        let line_style = if has_border {
            BorderLineStyle::Solid
        } else {
            BorderLineStyle::None
        };
        intern_border_fill(doc_info, doc_info_ext, [line_style; 4], bg)
    } else {
        0
    };

    let mut ps = ParaShape {
        alignment,
        margin_left: left_margin,
        margin_right: right_margin,
        indent,
        space_before,
        space_after,
        line_spacing_kind: LineSpacingKind::Percent,
        line_spacing_value,
        tab_def_id,
        border_fill_id,
        heading_kind,
        heading_level,
        keep_with_next,
        keep_lines_together,
        page_break_before,
        widow_orphan,
        condense,
        raw_data: Some(bytes[..PARA_SHAPE_LEN].to_vec()),
        ..ParaShape::default()
    };
    ps.raw_attrs = ps.encode_hwp5_attrs();
    ps
}

fn intern_tab_def(
    doc_info: &mut DocInfo,
    doc_info_ext: &mut DocInfoExt,
    stops: Vec<RichTabStop>,
) -> u16 {
    for existing in &doc_info_ext.rich_tab_defs {
        if existing.stops == stops {
            return existing.id;
        }
    }
    let id = doc_info.tab_defs.len() as u16;
    let rich = RichTabDef {
        id,
        auto_tab_left: false,
        auto_tab_right: false,
        stops,
        raw_data: None,
    };
    let legacy: TabDef = rich.to_legacy();
    doc_info.tab_defs.push(legacy);
    doc_info_ext.rich_tab_defs.push(rich);
    id
}

pub fn intern_border_fill(
    doc_info: &mut DocInfo,
    doc_info_ext: &mut DocInfoExt,
    edge_styles: [BorderLineStyle; 4],
    bg_color: Option<ColorRef>,
) -> u16 {
    let edges = edge_styles.map(|style| RichBorderEdge {
        style,
        width: HwpUnit::from_mm(0.12),
        color: ColorRef::BLACK,
    });
    for existing in &doc_info_ext.rich_border_fills {
        let same_bg = match (&existing.fill, bg_color) {
            (crate::model::FillBrush::None, None) => true,
            (crate::model::FillBrush::Solid(s), Some(c)) => s.background_color == Some(c),
            _ => false,
        };
        if existing.left == edges[0]
            && existing.right == edges[1]
            && existing.top == edges[2]
            && existing.bottom == edges[3]
            && same_bg
        {
            return existing.id;
        }
    }
    let id = doc_info.border_fills.len() as u16;
    let to_legacy_edge = |e: RichBorderEdge| BorderEdge {
        kind: e.style.to_legacy_kind(),
        width: e.width,
        color: e.color,
    };
    let legacy = BorderFill {
        id,
        left: to_legacy_edge(edges[0]),
        right: to_legacy_edge(edges[1]),
        top: to_legacy_edge(edges[2]),
        bottom: to_legacy_edge(edges[3]),
        background_color: bg_color,
    };
    let rich = RichBorderFill {
        id,
        left: edges[0],
        right: edges[1],
        top: edges[2],
        bottom: edges[3],
        fill: match bg_color {
            Some(c) => crate::model::FillBrush::Solid(SolidFill {
                background_color: Some(c),
                pattern_color: Some(ColorRef::BLACK),
                hatch_style: None,
                alpha: 0,
            }),
            None => crate::model::FillBrush::None,
        },
        ..RichBorderFill::default()
    };
    doc_info.border_fills.push(legacy);
    doc_info_ext.rich_border_fills.push(rich);
    id
}

pub fn map_hwp3_border_line(raw: u8) -> BorderLineStyle {
    match raw {
        0 => BorderLineStyle::None,
        1 => BorderLineStyle::Solid,
        2 => BorderLineStyle::DoubleSlim,
        3 => BorderLineStyle::Solid, // thick solid
        4 => BorderLineStyle::Dot,
        5 => BorderLineStyle::Dash,
        6 => BorderLineStyle::SlimThick,
        7 => BorderLineStyle::ThickSlim,
        _ => BorderLineStyle::Solid,
    }
}

pub fn map_hwp3_border_kind(raw: u8) -> BorderLineKind {
    map_hwp3_border_line(raw).to_legacy_kind()
}

pub fn intern_para_shape(doc_info: &mut DocInfo, ps: ParaShape) -> u16 {
    for existing in &doc_info.para_shapes {
        if existing.alignment == ps.alignment
            && existing.margin_left == ps.margin_left
            && existing.margin_right == ps.margin_right
            && existing.indent == ps.indent
            && existing.space_before == ps.space_before
            && existing.space_after == ps.space_after
            && existing.line_spacing_value == ps.line_spacing_value
            && existing.tab_def_id == ps.tab_def_id
            && existing.border_fill_id == ps.border_fill_id
            && existing.heading_kind == ps.heading_kind
            && existing.heading_level == ps.heading_level
            && existing.keep_with_next == ps.keep_with_next
            && existing.keep_lines_together == ps.keep_lines_together
            && existing.widow_orphan == ps.widow_orphan
            && existing.page_break_before == ps.page_break_before
            && existing.condense == ps.condense
        {
            return existing.id;
        }
    }
    doc_info.push_para_shape(ps)
}

/// Decoded 43-byte HWP 3.x `ParaHeader`.
#[derive(Debug, Clone)]
pub struct Hwp3ParaHeader {
    pub prev_para_shape: u8,
    pub n_chars: usize,
    pub n_lines: usize,
    pub char_shape_included: bool,
    pub flags: u8,
    pub special_ctrl_flags: u32,
    pub style_id: u16,
    pub default_char_shape: Hwp3CharShapeRaw,
    pub raw_bytes: [u8; PARA_HEADER_LEN],
}

impl Hwp3ParaHeader {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < PARA_HEADER_LEN {
            return None;
        }
        let mut raw_bytes = [0u8; PARA_HEADER_LEN];
        raw_bytes.copy_from_slice(&bytes[..PARA_HEADER_LEN]);
        Some(Self {
            prev_para_shape: bytes[0],
            n_chars: usize::from(read_u16_le(bytes, 1)),
            n_lines: usize::from(read_u16_le(bytes, 3)),
            char_shape_included: bytes[5] != 0,
            flags: bytes[6],
            special_ctrl_flags: read_u32_le(bytes, 7),
            style_id: u16::from(bytes[11]),
            default_char_shape: Hwp3CharShapeRaw::parse(&bytes[12..43]),
            raw_bytes,
        })
    }

    pub const fn page_break(&self) -> bool {
        (self.flags & 0x01) != 0
    }

    pub const fn column_break(&self) -> bool {
        (self.flags & 0x02) != 0
    }
}

/// Decode `n_lines` × 14-byte HWP 3.x `LineSeg` records into canonical `LineSeg` structs.
pub fn parse_hwp3_line_segs(bytes: &[u8], n_lines: usize) -> Vec<LineSeg> {
    let mut segs = Vec::with_capacity(n_lines.min(1024));
    let mut vpos = 0i32;
    for i in 0..n_lines {
        let off = i * LINE_SEG_LEN;
        if off + LINE_SEG_LEN > bytes.len() {
            break;
        }
        let text_start_pos = u32::from(read_u16_le(bytes, off));
        let line_height_hwp3 = i32::from(read_u16_le(bytes, off + 4));
        let line_height = HwpUnit::new(line_height_hwp3 * HWP3_UNIT_TO_HWPUNIT);
        let indent_x = HwpUnit::new(i32::from(read_u16_le(bytes, off + 6)) * HWP3_UNIT_TO_HWPUNIT);
        let raw_flags = u32::from(read_u16_le(bytes, off + 8));
        let seg_width =
            HwpUnit::new(i32::from(read_u16_le(bytes, off + 10)) * HWP3_UNIT_TO_HWPUNIT);
        let mut flags = 0u32;
        if i == 0 {
            flags |= LineSeg::FLAG_FIRST_LINE_OF_PARA;
        }
        if i + 1 == n_lines {
            flags |= LineSeg::FLAG_LAST_LINE_OF_PARA;
        }
        if (raw_flags & 0x01) != 0 {
            flags |= LineSeg::FLAG_PAGE_START;
        }
        if (raw_flags & 0x02) != 0 {
            flags |= LineSeg::FLAG_COLUMN_START;
        }
        segs.push(LineSeg {
            text_start_pos,
            vpos: HwpUnit::new(vpos),
            line_height,
            text_height: line_height,
            baseline_distance: HwpUnit::new((line_height.raw() * 85) / 100),
            line_spacing: HwpUnit::ZERO,
            column_start_x: indent_x,
            segment_width: seg_width,
            flags,
        });
        vpos = vpos.saturating_add(line_height.raw());
    }
    segs
}

/// Summary of trailing Additional Info Blocks parsed after the top-level paragraph sentinel.
#[derive(Debug, Clone, Default)]
pub struct ParsedTrailingInfoBlocks {
    /// Maps uppercased embedded picture filename (e.g. `"E$$00000.JPG"`) -> 1-based `BinDataItem.id`.
    pub picture_ids_by_name: BTreeMap<String, u16>,
    /// Extracted OLE storage bin_data ID + optional 16-byte Root Entry CLSID.
    pub ole_storages: Vec<(u16, Option<[u8; 16]>)>,
    /// Parsed hypertext target records from trailing block `id == 3`.
    pub hypertext_links: Vec<String>,
}

/// Parse trailing HWP 3.x Additional Info Blocks (`id: u32, len: u32, payload`) after the main paragraph stream.
pub fn parse_trailing_info_blocks(
    body: &[u8],
    start_pos: usize,
    doc_info: &mut DocInfo,
    doc_info_ext: &mut DocInfoExt,
    preservation: &mut UnknownPreservation,
) -> ParsedTrailingInfoBlocks {
    let mut out = ParsedTrailingInfoBlocks::default();
    let mut pos = start_pos;
    let max_blocks = 4096usize;
    let mut count = 0usize;

    while pos + 8 <= body.len() && count < max_blocks {
        let block_id = read_u32_le(body, pos);
        let block_len = read_u32_le(body, pos + 4) as usize;
        pos += 8;
        count += 1;

        if block_id == 0 {
            break;
        }
        if pos.saturating_add(block_len) > body.len() {
            if pos < body.len() {
                preservation.trailing_bytes.extend_from_slice(&body[pos..]);
            }
            break;
        }
        let payload = &body[pos..pos + block_len];
        pos += block_len;

        match block_id {
            1 => {
                // Embedded picture / binary data: 16B filename + 16B header + raw image payload
                if payload.len() >= 32 {
                    let fname_raw = &payload[0..16];
                    let fname = decode_kssm_str(fname_raw);
                    let raw_data = payload[32..].to_vec();
                    let ext = detect_image_extension(&fname, &raw_data);
                    let id = (doc_info.bin_data.len() as u16) + 1;
                    let item_name = if fname.is_empty() {
                        format!("BIN{id:04X}.{ext}")
                    } else {
                        fname.clone()
                    };
                    doc_info.bin_data.push(BinDataItem {
                        id,
                        name: item_name.clone(),
                        ext: ext.clone(),
                        data: raw_data.clone(),
                    });
                    doc_info_ext.rich_bin_data.push(RichBinDataItem {
                        id,
                        data_type: BinDataType::Embedding,
                        compression: BinDataCompression::Default,
                        status: BinDataStatus::Success,
                        abs_path: None,
                        rel_path: Some(item_name.clone()),
                        storage_id: id,
                        extension: ext,
                        bytes: BinDataBytes::Loaded(raw_data),
                        raw_data: Some(payload[..32].to_vec()),
                    });
                    if !fname.is_empty() {
                        out.picture_ids_by_name
                            .insert(fname.to_ascii_uppercase(), id);
                    }
                } else {
                    preservation
                        .raw_records
                        .push(RawRecord::new(0x3101, 0, payload.to_vec()));
                }
            }
            2 => {
                // Embedded OLE storage container (nested CFB)
                let root_clsid = extract_ole_root_clsid(payload);
                let id = (doc_info.bin_data.len() as u16) + 1;
                let name = format!("OLE{id:04X}.ole");
                doc_info.bin_data.push(BinDataItem {
                    id,
                    name: name.clone(),
                    ext: "ole".to_string(),
                    data: payload.to_vec(),
                });
                doc_info_ext.rich_bin_data.push(RichBinDataItem {
                    id,
                    data_type: BinDataType::Storage,
                    compression: BinDataCompression::NoCompress,
                    status: BinDataStatus::Success,
                    abs_path: None,
                    rel_path: Some(name.clone()),
                    storage_id: id,
                    extension: "ole".to_string(),
                    bytes: BinDataBytes::Loaded(payload.to_vec()),
                    raw_data: root_clsid.map(|c| c.to_vec()),
                });
                preservation
                    .extra_streams
                    .insert(format!("Hwp3Ole/{name}"), payload.to_vec());
                out.ole_storages.push((id, root_clsid));
            }
            3 => {
                // Hypertext link records
                if !payload.is_empty() {
                    let link_str = decode_kssm_str(payload);
                    if !link_str.is_empty() {
                        out.hypertext_links.push(link_str);
                    }
                }
                preservation
                    .raw_records
                    .push(RawRecord::new(0x3103, 0, payload.to_vec()));
            }
            other => {
                // Outline numbering definitions (e.g., id=4/5/6) & any unknown trailing info blocks
                preservation.raw_records.push(RawRecord::new(
                    0x3100 | ((other as u16) & 0x00FF),
                    0,
                    payload.to_vec(),
                ));
            }
        }
    }

    out
}

/// Extract 16-byte Root Entry CLSID (CFB directory entry offset `+80` wire order) from an embedded OLE2/CFB container payload.
pub fn extract_ole_root_clsid(bytes: &[u8]) -> Option<[u8; 16]> {
    let cursor = Cursor::new(bytes);
    let comp = cfb::CompoundFile::open(cursor).ok()?;
    let clsid_bytes = comp.root_entry().clsid().to_bytes_le();
    if clsid_bytes != [0u8; 16] {
        return Some(clsid_bytes);
    }
    // Check sub-storages for a promoted non-zero CLSID (HWP3 OLE container promotion)
    for entry in comp.walk() {
        if entry.is_storage() {
            let sub = entry.clsid().to_bytes_le();
            if sub != [0u8; 16] {
                return Some(sub);
            }
        }
    }
    Some(clsid_bytes)
}

fn detect_image_extension(filename: &str, data: &[u8]) -> String {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "jpg".to_string();
    }
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        return "png".to_string();
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return "gif".to_string();
    }
    if data.starts_with(b"BM") {
        return "bmp".to_string();
    }
    if data.starts_with(&[0xD7, 0xCD, 0xC6, 0x9A]) {
        return "wmf".to_string();
    }
    if let Some((_, ext)) = filename.rsplit_once('.') {
        let lower = ext.trim().to_ascii_lowercase();
        if !lower.is_empty() && lower.len() <= 8 {
            return lower;
        }
    }
    "bin".to_string()
}
