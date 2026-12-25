//! HWP 5.0 Table (`tbl ` + `TABLE` `0x4D` + `LIST_HEADER` `0x48`) parser producing
//! both legacy [`Table`] (100% backward compatible) and lossless [`RichTable`] + [`RichTableCell`].

use crate::model::{
    BinDataItem, Paragraph, RichBorderFill, RichTable, RichTableCell, Table, TableCell,
    TablePageBreak, TableRow, TableZone, VerticalAlign, VerticalTextMode,
};
use crate::parser::hwp5::controls::parse_ctrl_data;
use crate::parser::hwp5::record::{RecordRef, read_i16_le, read_u16_le, read_u32_le, tags};
use crate::parser::hwp5::section::consume_list_paragraphs;
use crate::parser::hwp5::shapes::{parse_caption_from_list_header, parse_common_obj_attr};
use crate::units::{HwpUnit, Margins};

/// Parse a `tbl ` control subtree into both legacy [`Table`] and lossless [`RichTable`].
pub fn parse_table_subtree_lossless(
    subtree: &[RecordRef<'_>],
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
    table_id: u32,
) -> (Table, RichTable) {
    let mut common = parse_common_obj_attr(subtree[0].data);
    let width = if common.width.raw() > 0 {
        common.width
    } else {
        HwpUnit::from_mm(150.0)
    };
    let height = if common.height.raw() > 0 {
        common.height
    } else {
        HwpUnit::from_mm(20.0)
    };
    common.width = width;
    common.height = height;

    let mut row_count = 1u16;
    let mut col_count = 1u16;
    let mut cell_spacing = HwpUnit::ZERO;
    let mut inner_margin = Margins::default();
    let mut row_sizes: Vec<u16> = Vec::new();
    let mut border_fill_id = 1u16;
    let mut zones: Vec<TableZone> = Vec::new();
    let mut page_break = TablePageBreak::Cell;
    let mut repeat_header = true;
    let mut raw_table_attr = 0x06u32;
    let mut raw_table_extra: Vec<u8> = Vec::new();
    let mut caption = None;
    let mut seen_table_rec = false;

    let mut rich_cells: Vec<RichTableCell> = Vec::new();
    let mut k = 1usize;

    while k < subtree.len() {
        let rec = subtree[k];
        if rec.tag_id == tags::TABLE && rec.data.len() >= 10 {
            seen_table_rec = true;
            let tbl_flags = read_u32_le(rec.data, 0).unwrap_or(0x06);
            raw_table_attr = tbl_flags;
            // Canonical HWP 5.0 TABLE page break bits (Spec §3.4 & model::CellBreakMode):
            // 0 = None, 1 = CellBreak (TablePageBreak::Cell), 2 = RowBreak (TablePageBreak::Table).
            page_break =
                crate::model::CellBreakMode::from_hwp5((tbl_flags & 0x03) as u8).to_legacy();
            repeat_header = (tbl_flags & (1 << 2)) != 0;
            row_count = read_u16_le(rec.data, 4).unwrap_or(1).max(1);
            col_count = read_u16_le(rec.data, 6).unwrap_or(1).max(1);
            cell_spacing = HwpUnit::new(i32::from(read_i16_le(rec.data, 8).unwrap_or(0)));

            if rec.data.len() >= 18 {
                inner_margin = Margins {
                    left: HwpUnit::new(i32::from(read_i16_le(rec.data, 10).unwrap_or(0))),
                    right: HwpUnit::new(i32::from(read_i16_le(rec.data, 12).unwrap_or(0))),
                    top: HwpUnit::new(i32::from(read_i16_le(rec.data, 14).unwrap_or(0))),
                    bottom: HwpUnit::new(i32::from(read_i16_le(rec.data, 16).unwrap_or(0))),
                };
            }

            let mut off = 18usize;
            row_sizes.clear();
            let capped_rows = usize::from(row_count).min(4096);
            for _ in 0..capped_rows {
                if let Some(rc) = read_u16_le(rec.data, off) {
                    row_sizes.push(rc);
                    off += 2;
                } else {
                    break;
                }
            }

            if let Some(bf) = read_u16_le(rec.data, off) {
                border_fill_id = bf;
                off += 2;
            }

            // Optional TableZone list (v5.0.1.0+): zone_count(u16) + zone_count * 10B
            if let Some(zone_count) = read_u16_le(rec.data, off) {
                off += 2;
                let zc = usize::from(zone_count).min(1024);
                for _ in 0..zc {
                    if off + 10 > rec.data.len() {
                        break;
                    }
                    zones.push(TableZone {
                        start_col: read_u16_le(rec.data, off).unwrap_or(0),
                        start_row: read_u16_le(rec.data, off + 2).unwrap_or(0),
                        end_col: read_u16_le(rec.data, off + 4).unwrap_or(0),
                        end_row: read_u16_le(rec.data, off + 6).unwrap_or(0),
                        border_fill_id: read_u16_le(rec.data, off + 8).unwrap_or(0),
                    });
                    off += 10;
                }
            }

            if off < rec.data.len() {
                raw_table_extra = rec.data[off..].to_vec();
            }
            k += 1;
        } else if rec.tag_id == tags::LIST_HEADER {
            let list_level = rec.level;
            // A LIST_HEADER appearing before TABLE or with < 34 bytes is a table caption list, not a cell.
            if !seen_table_rec || rec.data.len() < 34 {
                let (cap_paras, nk) = consume_list_paragraphs(
                    subtree,
                    k + 1,
                    list_level,
                    section_idx,
                    bin_data,
                    rich_border_fills,
                );
                if caption.is_none() && !cap_paras.is_empty() {
                    caption = Some(parse_caption_from_list_header(rec.data, cap_paras));
                }
                k = nk;
                continue;
            }

            // HWP 5.0 Cell LIST_HEADER (Spec Tables 67 & 82 erratum):
            // [0..2]: para_count (i16)
            // [2..6]: list_attr (u32): text_dir=(attr>>16)&7, line_wrap=(attr>>19)&3, vert_align=(attr>>21)&3
            // [6..8]: cell extended flags: bit 0 protect, bit 1 editable, bit 2 (0x04) is_header, bit 3 dirty
            // [8..10]: col, [10..12]: row, [12..14]: col_span, [14..16]: row_span
            // [16..20]: width, [20..24]: height
            // [24..32]: margins (left, right, top, bottom x i16)
            // [32..34]: border_fill_id
            let list_attr = read_u32_le(rec.data, 2).unwrap_or(1 << 21);
            let ext_flags = rec.data.get(6).copied().unwrap_or(0);
            let col = read_u16_le(rec.data, 8).unwrap_or(0);
            let row = read_u16_le(rec.data, 10).unwrap_or(0);
            let col_span = read_u16_le(rec.data, 12).unwrap_or(1).max(1);
            let row_span = read_u16_le(rec.data, 14).unwrap_or(1).max(1);
            let default_cell_w = width.raw() / i32::from(col_count.max(1));
            let cell_w =
                HwpUnit::new(read_u32_le(rec.data, 16).unwrap_or(default_cell_w as u32) as i32);
            let cell_h = HwpUnit::new(
                read_u32_le(rec.data, 20).unwrap_or(HwpUnit::from_mm(8.0).raw() as u32) as i32,
            );
            let margin = Margins {
                left: HwpUnit::new(i32::from(read_i16_le(rec.data, 24).unwrap_or(510))),
                right: HwpUnit::new(i32::from(read_i16_le(rec.data, 26).unwrap_or(510))),
                top: HwpUnit::new(i32::from(read_i16_le(rec.data, 28).unwrap_or(283))),
                bottom: HwpUnit::new(i32::from(read_i16_le(rec.data, 30).unwrap_or(283))),
            };
            let cell_bf = read_u16_le(rec.data, 32).unwrap_or(1);
            let is_header = (ext_flags & 0x04) != 0;
            let protect = (ext_flags & 0x01) != 0;
            let dirty = (ext_flags & 0x08) != 0;

            let mut field_name: Option<String> = None;
            let mut body_start = k + 1;
            if body_start < subtree.len()
                && subtree[body_start].tag_id == tags::CTRL_DATA
                && subtree[body_start].level > list_level
            {
                if let Some(params) = parse_ctrl_data(subtree[body_start].data) {
                    field_name = params.get_str("name").map(str::to_string);
                }
                body_start += 1;
            }

            let (mut cell_paras, nk) = consume_list_paragraphs(
                subtree,
                body_start,
                list_level,
                section_idx,
                bin_data,
                rich_border_fills,
            );
            k = nk;
            if cell_paras.is_empty() {
                cell_paras.push(Paragraph::default());
            }

            let legacy_cell = TableCell {
                col,
                row,
                col_span,
                row_span,
                width: cell_w,
                height: cell_h,
                border_fill_id: cell_bf,
                margin,
                vertical_align: VerticalAlign::Center,
                is_header,
                formula: None,
                paragraphs: cell_paras,
            };

            let mut rich_cell = RichTableCell::from(legacy_cell);
            rich_cell.apply_hwp5_list_attr(list_attr);
            rich_cell.protect = protect;
            rich_cell.dirty = dirty;
            rich_cell.field_name = field_name;
            if !matches!(rich_cell.text_direction, VerticalTextMode::Horizontal) {
                rich_cell.rotation_deg = 90;
            }
            if rec.data.len() > 34 {
                rich_cell.raw_list_extra = Some(rec.data[34..].to_vec());
            }
            // Hydrate cell diagonal border overrides from DocInfo's RichBorderFill table if present.
            if let Some(bf) = rich_border_fills.iter().find(|b| b.id == cell_bf) {
                rich_cell.diagonal_slash = bf.slash_diagonal;
                rich_cell.diagonal_backslash = bf.backslash_diagonal;
                if bf.slash_diagonal.is_active() || bf.backslash_diagonal.is_active() {
                    rich_cell.diagonal_edge = Some(bf.diagonal_edge);
                }
            }
            rich_cells.push(rich_cell);
        } else {
            k += 1;
        }
    }

    // Guard against absurdly large corrupted row_count headers on truncated/fuzzed files.
    let max_cell_rows = rich_cells
        .iter()
        .map(|c| usize::from(c.cell.row).saturating_add(1))
        .max()
        .unwrap_or(1);
    let safe_row_count =
        usize::from(row_count).min(max_cell_rows.max(usize::from(row_count.min(256))));

    let mut rich_rows: Vec<Vec<RichTableCell>> = (0..safe_row_count).map(|_| Vec::new()).collect();
    for rc in rich_cells {
        let r = (rc.cell.row as usize).min(rich_rows.len().saturating_sub(1));
        rich_rows[r].push(rc);
    }
    for row_vec in &mut rich_rows {
        row_vec.sort_by_key(|c| c.cell.col);
    }

    let legacy_rows: Vec<TableRow> = rich_rows
        .iter()
        .map(|row_vec| TableRow {
            cells: row_vec.iter().map(|rc| rc.cell.clone()).collect(),
        })
        .collect();

    let legacy_table = Table {
        id: table_id,
        row_count: safe_row_count as u16,
        col_count,
        width,
        height,
        cell_spacing,
        page_break,
        repeat_header,
        treat_as_char: common.treat_as_char,
        wrap_mode: common.text_wrap,
        outer_margin: common.out_margin,
        border_fill_id,
        rows: legacy_rows,
    };

    let mut rich_table = RichTable {
        id: table_id,
        common: common.clone(),
        row_count: safe_row_count as u16,
        col_count,
        cell_spacing,
        inner_margin,
        outer_margin: common.out_margin,
        row_sizes,
        border_fill_id,
        zones,
        break_mode: crate::model::CellBreakMode::CellBreak,
        repeat_header,
        caption,
        rows: rich_rows,
        raw_table_attr,
        raw_table_extra,
    };
    rich_table.apply_hwp5_table_attr(raw_table_attr);
    rich_table.common.caption = rich_table.caption.clone();

    (legacy_table, rich_table)
}
