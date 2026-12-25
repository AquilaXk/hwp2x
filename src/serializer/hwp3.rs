//! Clean-Room HWP 3.x (`V3.00`) Binary Serializer.
//!
//! Emits a valid HWP 3.00 file:
//! 1. 30-byte magic signature (`HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05`)
//! 2. 128-byte Document Information block (dimensions in `1/1800 inch`, margins, compression flag)
//! 3. 1008-byte Document Summary (9 × 56 `hnchar` fields)
//! 4. Raw-deflate compressed body stream containing:
//!    - 7-script KSSM/ASCII Font Name Table (`count: u16` + `count × 40B`)
//!    - Style Table (`count: u16` + `count × 238B`)
//!    - Paragraph Stream (43B `ParaHeader` + 187B `ParaShape` + `hnchar` stream with
//!      15-bit Johab Hangul encoding, Tab `9`, Table `10`, Header/Footer `16`, Footnote/Endnote `17`,
//!      terminated by the 43-byte empty-paragraph sentinel).

use crate::error::Result;
use crate::model::{
    Alignment, CharShape, Document, InlineControl, ParaShape, Paragraph, Table, UnderlineKind,
};
use crate::serializer::hwp5::compress_raw_deflate;
use crate::units::HwpUnit;

/// Exact 30-byte HWP 3.00 file signature.
pub const HWP3_MAGIC: &[u8; 30] = b"HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05";

/// Options controlling HWP 3.x serialization.
#[derive(Debug, Clone)]
pub struct Hwp3SerializeOptions {
    /// Raw-deflate compress the body stream (standard HWP 3.00 default = `true`).
    pub compress: bool,
}

impl Default for Hwp3SerializeOptions {
    fn default() -> Self {
        Self { compress: true }
    }
}

/// Serialize a `Document` IR into a valid HWP 3.00 binary.
pub fn serialize_hwp3(doc: &Document) -> Result<Vec<u8>> {
    serialize_hwp3_with_options(doc, &Hwp3SerializeOptions::default())
}

/// Serialize a `Document` IR into an HWP 3.00 binary with explicit options.
pub fn serialize_hwp3_with_options(doc: &Document, opts: &Hwp3SerializeOptions) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(2048);

    // 1. 30-byte Magic Signature
    out.extend_from_slice(HWP3_MAGIC);

    // 2. 128-byte Document Information block
    let doc_info_block = encode_hwp3_doc_info(doc, opts.compress);
    out.extend_from_slice(&doc_info_block);

    // 3. 1008-byte Document Summary (9 fields × 56 hnchar = 1008 bytes)
    let summary_block = encode_hwp3_summary(doc);
    out.extend_from_slice(&summary_block);

    // 4. Info Block (0 bytes)

    // 5. Body Stream (7-script fonts + style table + paragraph stream)
    let mut body = Vec::with_capacity(2048);
    encode_hwp3_font_table(&mut body, doc);
    encode_hwp3_style_table(&mut body, doc);
    encode_hwp3_paragraphs(&mut body, doc);

    if opts.compress {
        let compressed = compress_raw_deflate(&body)?;
        out.extend_from_slice(&compressed);
    } else {
        out.extend_from_slice(&body);
    }

    Ok(out)
}

fn hwpunit_to_hwp3(u: HwpUnit) -> u16 {
    // HWP 3.x uses 1/1800 inch = HwpUnit / 4
    (u.raw().max(0) / 4).min(u16::MAX as i32) as u16
}

fn encode_hwp3_doc_info(doc: &Document, compress: bool) -> [u8; 128] {
    let mut info = [0u8; 128];
    let pd = doc.sections.first().map(|s| s.page_def).unwrap_or_default();

    // +4: paper kind (3 = A4), +5: orientation (0 = portrait, 1 = landscape)
    info[4] = 3;
    info[5] = u8::from(pd.landscape);
    // +6..8: paper height, +8..10: paper width (in 1/1800 inch)
    info[6..8].copy_from_slice(&hwpunit_to_hwp3(pd.height).to_le_bytes());
    info[8..10].copy_from_slice(&hwpunit_to_hwp3(pd.width).to_le_bytes());
    // +10..24: margins (top, bottom, left, right, header, footer, gutter)
    info[10..12].copy_from_slice(&hwpunit_to_hwp3(pd.margins.top).to_le_bytes());
    info[12..14].copy_from_slice(&hwpunit_to_hwp3(pd.margins.bottom).to_le_bytes());
    info[14..16].copy_from_slice(&hwpunit_to_hwp3(pd.margins.left).to_le_bytes());
    info[16..18].copy_from_slice(&hwpunit_to_hwp3(pd.margins.right).to_le_bytes());
    info[18..20].copy_from_slice(&hwpunit_to_hwp3(pd.header_margin).to_le_bytes());
    info[20..22].copy_from_slice(&hwpunit_to_hwp3(pd.footer_margin).to_le_bytes());
    info[22..24].copy_from_slice(&hwpunit_to_hwp3(pd.gutter).to_le_bytes());

    // +96..98: encryption flag = 0 (unencrypted)
    info[96..98].copy_from_slice(&0u16.to_le_bytes());
    // +124: compression flag (1 = compressed, 0 = uncompressed)
    info[124] = u8::from(compress);
    // +126..128: info block length = 0
    info[126..128].copy_from_slice(&0u16.to_le_bytes());
    info
}

fn encode_hwp3_summary(doc: &Document) -> [u8; 1008] {
    let mut buf = [0u8; 1008];
    let fields: [&str; 9] = [
        &doc.summary.title,
        &doc.summary.subject,
        &doc.summary.author,
        &doc.summary.created,
        &doc.summary.keywords,
        "",
        "",
        "",
        "",
    ];
    for (idx, field) in fields.iter().enumerate() {
        let base = idx * 112;
        for (ci, ch) in field.chars().take(55).enumerate() {
            let hn = unicode_to_hnchar(ch);
            buf[base + ci * 2..base + ci * 2 + 2].copy_from_slice(&hn.to_le_bytes());
        }
    }
    buf
}

fn encode_hwp3_font_table(body: &mut Vec<u8>, doc: &Document) {
    let fonts: Vec<&str> = if doc.doc_info.fonts.is_empty() {
        vec!["Batang"]
    } else {
        doc.doc_info.fonts.iter().map(|f| f.name.as_str()).collect()
    };
    // 7 script buckets: Hangul, English, Hanja, Japanese, Other, Symbol, User
    for _script in 0..7 {
        let count = fonts.len().min(u16::MAX as usize) as u16;
        body.extend_from_slice(&count.to_le_bytes());
        for name in fonts.iter().take(count as usize) {
            let mut slot = [0u8; 40];
            let ascii_bytes = encode_kssm_font_name(name);
            let copy_len = ascii_bytes.len().min(39);
            slot[..copy_len].copy_from_slice(&ascii_bytes[..copy_len]);
            body.extend_from_slice(&slot);
        }
    }
}

fn encode_kssm_font_name(name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(40);
    for ch in name.chars() {
        if ch.is_ascii() {
            out.push(ch as u8);
        } else {
            let hn = unicode_to_hnchar(ch);
            if hn >= 0x8000 {
                out.push((hn >> 8) as u8);
                out.push((hn & 0xFF) as u8);
            } else if (0x20..=0x7E).contains(&hn) {
                out.push(hn as u8);
            }
        }
        if out.len() >= 38 {
            break;
        }
    }
    if out.is_empty() {
        out.extend_from_slice(b"Batang");
    }
    out
}

fn encode_hwp3_style_table(body: &mut Vec<u8>, doc: &Document) {
    let styles = &doc.doc_info.styles;
    let count = styles.len().max(1).min(u16::MAX as usize) as u16;
    body.extend_from_slice(&count.to_le_bytes());
    if styles.is_empty() {
        let mut rec = [0u8; 238];
        rec[..6].copy_from_slice(b"Normal");
        rec[20..51].copy_from_slice(&encode_hwp3_char_shape(&CharShape::default()));
        rec[51..238].copy_from_slice(&encode_hwp3_para_shape(&ParaShape::default()));
        body.extend_from_slice(&rec);
    } else {
        for st in styles.iter().take(count as usize) {
            let mut rec = [0u8; 238];
            let name_bytes = encode_kssm_font_name(if !st.english_name.is_empty() {
                &st.english_name
            } else {
                &st.name
            });
            let copy_len = name_bytes.len().min(19);
            rec[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
            let cs = doc.doc_info.char_shape(st.char_shape_id);
            let ps = doc.doc_info.para_shape(st.para_shape_id);
            rec[20..51].copy_from_slice(&encode_hwp3_char_shape(&cs));
            rec[51..238].copy_from_slice(&encode_hwp3_para_shape(&ps));
            body.extend_from_slice(&rec);
        }
    }
}

fn encode_hwp3_char_shape(cs: &CharShape) -> [u8; 31] {
    let mut b = [0u8; 31];
    // +0..2: font size in 1/1800 inch (HwpUnit / 4)
    let sz = hwpunit_to_hwp3(cs.base_size).max(100);
    b[0..2].copy_from_slice(&sz.to_le_bytes());
    // +2..9: 7 font indices (u8 each)
    for i in 0..7 {
        b[2 + i] = cs.font_ids[i].min(255) as u8;
    }
    // +9..16: 7 ratio bytes (default 100)
    b[9..16].copy_from_slice(&cs.ratios);
    // +16..23: 7 spacing bytes
    for i in 0..7 {
        b[16 + i] = cs.spacings[i] as u8;
    }
    // +25: style bitflags (bit 0 italic, bit 1 bold, bit 2 underline, bit 3 outline, bit 4 shadow)
    let mut flags = 0u8;
    if cs.italic {
        flags |= 1 << 0;
    }
    if cs.bold {
        flags |= 1 << 1;
    }
    if cs.underline != UnderlineKind::None {
        flags |= 1 << 2;
    }
    if cs.outline {
        flags |= 1 << 3;
    }
    if cs.shadow {
        flags |= 1 << 4;
    }
    b[25] = flags;
    b
}

fn encode_hwp3_para_shape(ps: &ParaShape) -> [u8; 187] {
    let mut b = [0u8; 187];
    // +0..2: left margin, +2..4: right margin, +4..6: indent (in 1/1800 in)
    b[0..2].copy_from_slice(&hwpunit_to_hwp3(ps.margin_left).to_le_bytes());
    b[2..4].copy_from_slice(&hwpunit_to_hwp3(ps.margin_right).to_le_bytes());
    let indent = (ps.indent.raw() / 4).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    b[4..6].copy_from_slice(&indent.to_le_bytes());
    // +6..8: line spacing (%)
    let ls = ps.line_spacing_value.clamp(50, 500) as u16;
    b[6..8].copy_from_slice(&ls.to_le_bytes());
    // +8..10: space_before, +10..12: space_after
    b[8..10].copy_from_slice(&hwpunit_to_hwp3(ps.space_before).to_le_bytes());
    b[10..12].copy_from_slice(&hwpunit_to_hwp3(ps.space_after).to_le_bytes());
    // +12: alignment (0=Justify, 1=Left, 2=Right, 3=Center, 4=Distribute, 5=Divide)
    b[12] = match ps.alignment {
        Alignment::Justify => 0,
        Alignment::Left => 1,
        Alignment::Right => 2,
        Alignment::Center => 3,
        Alignment::Distribute => 4,
        Alignment::DistributeSpace => 5,
    };
    b
}

fn encode_hwp3_paragraphs(body: &mut Vec<u8>, doc: &Document) {
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            encode_hwp3_single_para(body, doc, para);
        }
    }
    // End-of-paragraph-list sentinel (43 zero bytes: prev_para_shape=0, n_chars=0)
    body.extend_from_slice(&[0u8; 43]);
}

fn encode_hwp3_single_para(body: &mut Vec<u8>, doc: &Document, para: &Paragraph) {
    // Build hnchar stream & collect special control payloads (tables, footnotes, etc.)
    let mut chars: Vec<u16> = Vec::new();
    let mut ctrl_payloads: Vec<Vec<u8>> = Vec::new();

    for run in &para.runs {
        for ch in run.text.chars() {
            chars.push(unicode_to_hnchar(ch));
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Tab => {
                    // Special code 9: 4 hnchar slots
                    chars.extend_from_slice(&[9, 0, 0, 9]);
                }
                InlineControl::LineBreak => {
                    chars.push(0x000A);
                }
                InlineControl::Field(f) => {
                    for ch in f.text.chars() {
                        chars.push(unicode_to_hnchar(ch));
                    }
                }
                InlineControl::Equation(eq) => {
                    for ch in eq.script.chars() {
                        chars.push(unicode_to_hnchar(ch));
                    }
                }
                InlineControl::Table(tbl) => {
                    // Special code 10: Table box (4 hnchar slots in text stream)
                    chars.extend_from_slice(&[10, 0, 0, 10]);
                    let mut tbuf = Vec::new();
                    encode_hwp3_table(&mut tbuf, doc, tbl);
                    ctrl_payloads.push(tbuf);
                }
                InlineControl::Footnote(fn_obj) => {
                    // Special code 17: Footnote/Endnote (4 hnchar slots)
                    chars.extend_from_slice(&[17, 0, 0, 17]);
                    let mut fbuf = Vec::new();
                    // Minimal HWP3 footnote header (14 bytes) + paragraphs + sentinel
                    let mut fhdr = [0u8; 14];
                    fhdr[0..2].copy_from_slice(&fn_obj.number.to_le_bytes());
                    fhdr[2] = u8::from(fn_obj.is_endnote);
                    fbuf.extend_from_slice(&fhdr);
                    for p in &fn_obj.paragraphs {
                        encode_hwp3_single_para(&mut fbuf, doc, p);
                    }
                    fbuf.extend_from_slice(&[0u8; 43]);
                    ctrl_payloads.push(fbuf);
                }
                _ => {}
            }
        }
    }
    // Paragraph terminator 0x000D
    chars.push(0x000D);

    let ps = doc.doc_info.para_shape(para.para_shape_id);
    let base_cs_id = para.runs.first().map(|r| r.char_shape_id).unwrap_or(0);
    let cs = doc.doc_info.char_shape(base_cs_id);

    // 43-byte ParaHeader
    let mut ph = [0u8; 43];
    ph[0] = 0; // prev_para_shape = 0 (include 187B ParaShape below)
    let n_chars = chars.len().min(u16::MAX as usize) as u16;
    ph[1..3].copy_from_slice(&n_chars.to_le_bytes());
    ph[3..5].copy_from_slice(&0u16.to_le_bytes()); // n_lines = 0 (no LineSeg array)
    ph[5] = 0; // char_shape_included = 0 (use base CharShape in header)
    ph[6] = if para.page_break { 1 } else { 0 }; // flags
    ph[7] = if !ctrl_payloads.is_empty() { 1 } else { 0 }; // special_flags
    ph[8] = para.style_id as u8;
    ph[9..40].copy_from_slice(&encode_hwp3_char_shape(&cs));
    body.extend_from_slice(&ph);

    // 187-byte ParaShape (because prev_para_shape == 0)
    body.extend_from_slice(&encode_hwp3_para_shape(&ps));

    // hnchar stream (u16 LE) — interleave special control payloads immediately after their 4-unit code
    let mut ctrl_idx = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if matches!(ch, 10 | 17) && i + 3 < chars.len() && chars[i + 3] == ch {
            for &u in &chars[i..i + 4] {
                body.extend_from_slice(&u.to_le_bytes());
            }
            if let Some(payload) = ctrl_payloads.get(ctrl_idx) {
                body.extend_from_slice(payload);
            }
            ctrl_idx += 1;
            i += 4;
        } else {
            body.extend_from_slice(&ch.to_le_bytes());
            i += 1;
        }
    }
}

fn encode_hwp3_table(out: &mut Vec<u8>, doc: &Document, tbl: &Table) {
    let flat_cells: Vec<&crate::model::TableCell> =
        tbl.rows.iter().flat_map(|r| r.cells.iter()).collect();
    let cell_count: u16 = flat_cells.len().min(u16::MAX as usize) as u16;

    // Infer column widths & row heights in HWP 3.x 1/1800 in units so cell (x, y, w, h)
    // reconstructs exact (col, row, col_span, row_span) during HWP 3.x parsing.
    let col_count = usize::from(
        tbl.col_count.max(
            flat_cells
                .iter()
                .map(|c| c.col.saturating_add(c.col_span.max(1)))
                .max()
                .unwrap_or(1),
        ),
    )
    .max(1);
    let row_count = usize::from(
        tbl.row_count.max(
            flat_cells
                .iter()
                .map(|c| c.row.saturating_add(c.row_span.max(1)))
                .max()
                .unwrap_or(1),
        ),
    )
    .max(1);

    let default_col_w = (hwpunit_to_hwp3(tbl.width) / (col_count as u16).max(1)).max(100);
    let default_row_h = hwpunit_to_hwp3(HwpUnit::from_mm(8.0)).max(100);
    let mut col_widths = vec![0u16; col_count];
    let mut row_heights = vec![0u16; row_count];

    for cell in &flat_cells {
        let c = usize::from(cell.col);
        let r = usize::from(cell.row);
        if cell.col_span <= 1 && c < col_count {
            let w = hwpunit_to_hwp3(cell.width);
            if w > col_widths[c] {
                col_widths[c] = w;
            }
        }
        if cell.row_span <= 1 && r < row_count {
            let h = hwpunit_to_hwp3(cell.height);
            if h > row_heights[r] {
                row_heights[r] = h;
            }
        }
    }
    for w in &mut col_widths {
        if *w == 0 {
            *w = default_col_w;
        }
    }
    for h in &mut row_heights {
        if *h == 0 {
            *h = default_row_h;
        }
    }

    let mut col_x = vec![0u16; col_count + 1];
    for c in 0..col_count {
        col_x[c + 1] = col_x[c].saturating_add(col_widths[c]);
    }
    let mut row_y = vec![0u16; row_count + 1];
    for r in 0..row_count {
        row_y[r + 1] = row_y[r].saturating_add(row_heights[r]);
    }

    let box_w = hwpunit_to_hwp3(tbl.width).max(col_x[col_count]);
    let box_h = hwpunit_to_hwp3(tbl.height).max(row_y[row_count]);

    // 84-byte HWP 3.x Table/Box header (spec offsets matching parser/hwp3/controls.rs)
    let mut hdr = [0u8; 84];
    hdr[8] = if tbl.treat_as_char { 0 } else { 1 };
    hdr[18..20].copy_from_slice(&hwpunit_to_hwp3(tbl.outer_margin.left).to_le_bytes());
    hdr[20..22].copy_from_slice(&hwpunit_to_hwp3(tbl.outer_margin.right).to_le_bytes());
    hdr[22..24].copy_from_slice(&hwpunit_to_hwp3(tbl.outer_margin.top).to_le_bytes());
    hdr[24..26].copy_from_slice(&hwpunit_to_hwp3(tbl.outer_margin.bottom).to_le_bytes());
    hdr[42..44].copy_from_slice(&box_w.to_le_bytes());
    hdr[44..46].copy_from_slice(&box_h.to_le_bytes());
    // Spec offsets 80..84: cell_count (u16 LE) and box_type (u16 LE, 0 = Table)
    hdr[80..82].copy_from_slice(&cell_count.to_le_bytes());
    hdr[82..84].copy_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&hdr);

    // Cell definitions (27 bytes each in HWP 3.00)
    for cell in flat_cells.iter().take(cell_count as usize) {
        let mut cdef = [0u8; 27];
        let c0 = usize::from(cell.col).min(col_count.saturating_sub(1));
        let r0 = usize::from(cell.row).min(row_count.saturating_sub(1));
        let c1 = c0
            .saturating_add(usize::from(cell.col_span.max(1)))
            .min(col_count);
        let r1 = r0
            .saturating_add(usize::from(cell.row_span.max(1)))
            .min(row_count);
        let x = col_x[c0];
        let y = row_y[r0];
        let w = col_x[c1].saturating_sub(x).max(1);
        let h = row_y[r1].saturating_sub(y).max(1);

        cdef[0] = cell.col.min(u8::MAX as u16) as u8;
        cdef[1] = cell.row.min(u8::MAX as u16) as u8;
        cdef[4..6].copy_from_slice(&x.to_le_bytes());
        cdef[6..8].copy_from_slice(&y.to_le_bytes());
        cdef[8..10].copy_from_slice(&w.to_le_bytes());
        cdef[10..12].copy_from_slice(&h.to_le_bytes());
        cdef[19..23].copy_from_slice(&[1, 1, 1, 1]);
        out.extend_from_slice(&cdef);
    }

    // Per-cell paragraph lists, each terminated by 43-byte empty paragraph sentinel
    for cell in flat_cells.iter().take(cell_count as usize) {
        for p in &cell.paragraphs {
            encode_hwp3_single_para(out, doc, p);
        }
        out.extend_from_slice(&[0u8; 43]);
    }

    // HWP 3.00 boxes always include a trailing caption paragraph list terminated by a 43B sentinel
    out.extend_from_slice(&[0u8; 43]);
}

/// Encode a Unicode character into an HWP 3.x 16-bit `hnchar` (ASCII or 15-bit Johab Hangul).
///
/// Uses the standard KS C 5601-1987 Annex 3 Johab 5-bit `(cho, jung, jong)` code tables
/// for all 11,172 modern Hangul syllables (`U+AC00..=U+D7A3`).
pub fn unicode_to_hnchar(ch: char) -> u16 {
    let cp = ch as u32;
    // Direct printable ASCII
    if (0x0020..=0x007E).contains(&cp) {
        return cp as u16;
    }
    // Modern Hangul syllables (U+AC00..=U+D7A3) -> 15-bit Johab (MSB 1)
    if (0xAC00..=0xD7A3).contains(&cp) {
        const CHO_MAP: [u16; 19] = [
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
        ];
        const JUNG_MAP: [u16; 21] = [
            3, 4, 5, 6, 7, 10, 11, 12, 13, 14, 15, 18, 19, 20, 21, 22, 23, 26, 27, 28, 29,
        ];
        const JONG_MAP: [u16; 28] = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28, 29,
        ];
        let s_idx = (cp - 0xAC00) as usize;
        let cho = s_idx / (21 * 28);
        let jung = (s_idx % (21 * 28)) / 28;
        let jong = s_idx % 28;
        return 0x8000 | (CHO_MAP[cho] << 10) | (JUNG_MAP[jung] << 5) | JONG_MAP[jong];
    }
    // Common punctuation & spaces
    match ch {
        '\u{00A0}' => 30, // non-breaking space
        '\u{3000}' => 31, // fixed-width space
        '—' | '–' | '―' => '-' as u16,
        '“' | '”' => '"' as u16,
        '‘' | '’' => '\'' as u16,
        '·' | '•' => '*' as u16,
        _ => b'?' as u16,
    }
}
