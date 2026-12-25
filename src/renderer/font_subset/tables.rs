//! Reconstruction of TrueType subset tables:
//! `head`, `hhea`, `hmtx`, `maxp`, `cmap` (Format 4 + Format 12), `name`, `OS/2`, and `post` (Format 3.0).

use super::closure::GlyphClosure;
use super::glyf::GlyphBBox;
use super::sfnt::{SubsetError, read_i16_be, read_u16_be, read_u32_be};
use std::collections::BTreeMap;

/// Reconstructed horizontal metrics metadata.
#[derive(Debug, Clone)]
pub struct RebuiltHheaHmtx {
    pub hhea: Vec<u8>,
    pub hmtx: Vec<u8>,
    pub ascender: i16,
    pub descender: i16,
}

/// Rebuild `head` table with `checkSumAdjustment = 0` and updated `indexToLocFormat`.
pub fn rebuild_head(
    src_head: &[u8],
    index_to_loc_format: i16,
) -> Result<(Vec<u8>, u16, [i16; 4]), SubsetError> {
    if src_head.len() < 54 {
        return Err(SubsetError::MalformedTable("head"));
    }
    let mut head = src_head[..54].to_vec();
    let units_per_em = read_u16_be(&head, 18).ok_or(SubsetError::MalformedTable("head"))?;
    if !(16..=16384).contains(&units_per_em) {
        return Err(SubsetError::MalformedTable("head"));
    }
    let bbox = [
        read_i16_be(&head, 36).unwrap_or(0),
        read_i16_be(&head, 38).unwrap_or(0),
        read_i16_be(&head, 40).unwrap_or(units_per_em as i16),
        read_i16_be(&head, 42).unwrap_or(units_per_em as i16),
    ];
    // Zero checkSumAdjustment (filled in during SFNT assembly)
    head[8..12].copy_from_slice(&0u32.to_be_bytes());
    // Set indexToLocFormat
    head[50..52].copy_from_slice(&index_to_loc_format.to_be_bytes());
    Ok((head, units_per_em, bbox))
}

/// Rebuild `hhea` and `hmtx` tables for dense remapped GIDs `0..K`.
pub fn rebuild_hhea_and_hmtx(
    src_hhea: &[u8],
    src_hmtx: &[u8],
    closure: &GlyphClosure,
    bboxes: &[GlyphBBox],
) -> Result<RebuiltHheaHmtx, SubsetError> {
    if src_hhea.len() < 36 {
        return Err(SubsetError::MalformedTable("hhea"));
    }
    let src_num_hmetrics =
        usize::from(read_u16_be(src_hhea, 34).ok_or(SubsetError::MalformedTable("hhea"))?);
    if src_num_hmetrics == 0 || src_hmtx.len() < src_num_hmetrics * 4 {
        return Err(SubsetError::MalformedTable("hmtx"));
    }

    let last_src_adv = read_u16_be(src_hmtx, (src_num_hmetrics - 1) * 4)
        .ok_or(SubsetError::MalformedTable("hmtx"))?;

    let mut metrics: Vec<(u16, i16)> = Vec::with_capacity(closure.new_to_old.len());
    for &old_gid in &closure.new_to_old {
        let g = usize::from(old_gid);
        let (adv, lsb) = if g < src_num_hmetrics {
            let adv = read_u16_be(src_hmtx, g * 4).unwrap_or(last_src_adv);
            let lsb = read_i16_be(src_hmtx, g * 4 + 2).unwrap_or(0);
            (adv, lsb)
        } else {
            let lsb_off = src_num_hmetrics * 4 + (g - src_num_hmetrics) * 2;
            let lsb = read_i16_be(src_hmtx, lsb_off).unwrap_or(0);
            (last_src_adv, lsb)
        };
        metrics.push((adv, lsb));
    }

    // Optimize trailing run of identical advance widths
    let k = metrics.len();
    let mut num_hmetrics = k;
    if k > 1 {
        let last_adv = metrics[k - 1].0;
        while num_hmetrics > 1 && metrics[num_hmetrics - 2].0 == last_adv {
            num_hmetrics -= 1;
        }
    }

    let mut hmtx = Vec::with_capacity(num_hmetrics * 4 + (k - num_hmetrics) * 2);
    for &(adv, lsb) in &metrics[..num_hmetrics] {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&lsb.to_be_bytes());
    }
    for &(_, lsb) in &metrics[num_hmetrics..] {
        hmtx.extend_from_slice(&lsb.to_be_bytes());
    }

    // Recompute horizontal extrema for hhea
    let mut adv_max = 0u16;
    let mut min_lsb = i16::MAX;
    let mut min_rsb = i16::MAX;
    let mut x_max_extent = i16::MIN;
    let mut any_non_empty = false;

    for (idx, &(adv, lsb)) in metrics.iter().enumerate() {
        adv_max = adv_max.max(adv);
        if let Some(bb) = bboxes.get(idx)
            && !bb.is_empty
        {
            any_non_empty = true;
            min_lsb = min_lsb.min(lsb);
            let width = i32::from(bb.x_max) - i32::from(bb.x_min);
            let rsb = (i32::from(adv) - (i32::from(lsb) + width))
                .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            let extent =
                (i32::from(lsb) + width).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            min_rsb = min_rsb.min(rsb);
            x_max_extent = x_max_extent.max(extent);
        }
    }
    if !any_non_empty {
        min_lsb = 0;
        min_rsb = 0;
        x_max_extent = 0;
    }

    let mut hhea = src_hhea[..36].to_vec();
    let ascender = read_i16_be(&hhea, 4).unwrap_or(800);
    let descender = read_i16_be(&hhea, 6).unwrap_or(-200);
    hhea[10..12].copy_from_slice(&adv_max.to_be_bytes());
    hhea[12..14].copy_from_slice(&min_lsb.to_be_bytes());
    hhea[14..16].copy_from_slice(&min_rsb.to_be_bytes());
    hhea[16..18].copy_from_slice(&x_max_extent.to_be_bytes());
    hhea[34..36].copy_from_slice(&(num_hmetrics as u16).to_be_bytes());

    Ok(RebuiltHheaHmtx {
        hhea,
        hmtx,
        ascender,
        descender,
    })
}

/// Rebuild `maxp` table preserving all TrueType maxima while updating `numGlyphs`.
pub fn rebuild_maxp(src_maxp: &[u8], new_glyph_count: u16) -> Result<Vec<u8>, SubsetError> {
    if src_maxp.len() < 6 {
        return Err(SubsetError::MalformedTable("maxp"));
    }
    let version = read_u32_be(src_maxp, 0).ok_or(SubsetError::MalformedTable("maxp"))?;
    let mut maxp = if version == 0x0001_0000 && src_maxp.len() >= 32 {
        src_maxp[..32].to_vec()
    } else {
        src_maxp[..6].to_vec()
    };
    maxp[4..6].copy_from_slice(&new_glyph_count.to_be_bytes());
    Ok(maxp)
}

/// Rebuild minimal `cmap` table containing:
/// - Subtable 1: Platform 3, Encoding 1 (Windows Unicode BMP), **Format 4**
/// - Subtable 2: Platform 3, Encoding 10 (Windows Unicode Full), **Format 12**
pub fn rebuild_cmap(unicode_to_new_gid: &BTreeMap<u32, u16>) -> Vec<u8> {
    let format4 = build_cmap_format4(unicode_to_new_gid);
    let format12 = build_cmap_format12(unicode_to_new_gid);

    // Header: version (2) + numTables (2) + 2 encoding records (16) = 20 bytes
    let num_tables = 2u16;
    let f4_offset = 4u32 + u32::from(num_tables) * 8;
    let f12_offset = f4_offset + format4.len() as u32;

    let mut out = Vec::with_capacity(f12_offset as usize + format12.len());
    out.extend_from_slice(&0u16.to_be_bytes()); // version 0
    out.extend_from_slice(&num_tables.to_be_bytes());

    // Record 1: Platform 3 (Windows), Encoding 1 (Unicode BMP) -> Format 4
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&f4_offset.to_be_bytes());

    // Record 2: Platform 3 (Windows), Encoding 10 (Unicode Full) -> Format 12
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&10u16.to_be_bytes());
    out.extend_from_slice(&f12_offset.to_be_bytes());

    out.extend_from_slice(&format4);
    out.extend_from_slice(&format12);
    out
}

/// Build an OpenType `cmap` Format 4 subtable for all BMP (`<= 0xFFFE`) codepoints.
fn build_cmap_format4(unicode_to_new_gid: &BTreeMap<u32, u16>) -> Vec<u8> {
    // Group contiguous BMP runs where BOTH codepoint AND gid step by +1 so idDelta suffices.
    struct Seg {
        start: u16,
        end: u16,
        delta: i16,
        gids: Option<Vec<u16>>,
    }
    let mut segs: Vec<Seg> = Vec::new();
    for (&cp, &gid) in unicode_to_new_gid {
        if cp > 0xFFFE {
            break;
        }
        let cp16 = cp as u16;
        let delta = gid.wrapping_sub(cp16) as i16;
        if let Some(last) = segs.last_mut()
            && cp16 == last.end + 1
            && last.gids.is_none()
            && delta == last.delta
        {
            last.end = cp16;
            continue;
        }
        segs.push(Seg {
            start: cp16,
            end: cp16,
            delta,
            gids: None,
        });
    }

    // If pure idDelta segments would exceed Format 4's u16 length limit (65,535 bytes),
    // merge adjacent codepoint-contiguous segments using idRangeOffset + glyphIdArray.
    let est_len = 16 + (segs.len() + 1) * 8;
    if est_len > usize::from(u16::MAX) {
        let mut merged: Vec<Seg> = Vec::new();
        for (&cp, &gid) in unicode_to_new_gid {
            if cp > 0xFFFE {
                break;
            }
            let cp16 = cp as u16;
            if let Some(last) = merged.last_mut()
                && cp16 == last.end + 1
            {
                last.end = cp16;
                if let Some(vec) = &mut last.gids {
                    vec.push(gid);
                } else {
                    let prev_delta = last.delta;
                    let mut vec = Vec::with_capacity(usize::from(last.end - last.start) + 1);
                    for c in last.start..cp16 {
                        vec.push(c.wrapping_add(prev_delta as u16));
                    }
                    vec.push(gid);
                    last.delta = 0;
                    last.gids = Some(vec);
                }
                continue;
            }
            merged.push(Seg {
                start: cp16,
                end: cp16,
                delta: gid.wrapping_sub(cp16) as i16,
                gids: None,
            });
        }
        segs = merged;
    }

    // Mandatory terminal sentinel segment 0xFFFF..=0xFFFF -> delta 1 (gid 0)
    segs.push(Seg {
        start: 0xFFFF,
        end: 0xFFFF,
        delta: 1,
        gids: None,
    });

    let seg_count = segs.len() as u16;
    let seg_count_x2 = seg_count * 2;
    let entry_selector = (u16::BITS - 1 - seg_count.leading_zeros()) as u16;
    let search_range = (1u16 << entry_selector) * 2;
    let range_shift = seg_count_x2 - search_range;

    let mut glyph_id_array: Vec<u16> = Vec::new();
    let mut id_range_offsets: Vec<u16> = Vec::with_capacity(segs.len());
    for (idx, s) in segs.iter().enumerate() {
        if let Some(vec) = &s.gids {
            let remaining_segs = segs.len() - idx;
            let byte_off = (remaining_segs + glyph_id_array.len()) * 2;
            id_range_offsets.push(byte_off as u16);
            glyph_id_array.extend_from_slice(vec);
        } else {
            id_range_offsets.push(0);
        }
    }

    let length = 16 + usize::from(seg_count) * 8 + glyph_id_array.len() * 2;
    let mut out = Vec::with_capacity(length);
    out.extend_from_slice(&4u16.to_be_bytes()); // format = 4
    out.extend_from_slice(&(length.min(usize::from(u16::MAX)) as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // language
    out.extend_from_slice(&seg_count_x2.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    for s in &segs {
        out.extend_from_slice(&s.end.to_be_bytes());
    }
    out.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for s in &segs {
        out.extend_from_slice(&s.start.to_be_bytes());
    }
    for s in &segs {
        out.extend_from_slice(&s.delta.to_be_bytes());
    }
    for &ro in &id_range_offsets {
        out.extend_from_slice(&ro.to_be_bytes());
    }
    for &gid in &glyph_id_array {
        out.extend_from_slice(&gid.to_be_bytes());
    }
    out
}

/// Build an OpenType `cmap` Format 12 subtable covering all mapped Unicode scalars (BMP + astral).
fn build_cmap_format12(unicode_to_new_gid: &BTreeMap<u32, u16>) -> Vec<u8> {
    struct Group {
        start_cp: u32,
        end_cp: u32,
        start_gid: u32,
    }
    let mut groups: Vec<Group> = Vec::new();
    for (&cp, &gid) in unicode_to_new_gid {
        let gid32 = u32::from(gid);
        if let Some(last) = groups.last_mut()
            && cp == last.end_cp + 1
            && gid32 == last.start_gid + (cp - last.start_cp)
        {
            last.end_cp = cp;
            continue;
        }
        groups.push(Group {
            start_cp: cp,
            end_cp: cp,
            start_gid: gid32,
        });
    }

    let length = 16 + groups.len() * 12;
    let mut out = Vec::with_capacity(length);
    out.extend_from_slice(&12u16.to_be_bytes()); // format = 12
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&(length as u32).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // language
    out.extend_from_slice(&(groups.len() as u32).to_be_bytes());
    for g in &groups {
        out.extend_from_slice(&g.start_cp.to_be_bytes());
        out.extend_from_slice(&g.end_cp.to_be_bytes());
        out.extend_from_slice(&g.start_gid.to_be_bytes());
    }
    out
}

/// Rebuild Format 0 `name` table with Windows Unicode BMP `(3, 1, 0x0409)` NameIDs 1..=6.
/// Returns `(name_table_bytes, tagged_postscript_name)`.
pub fn rebuild_name(src_name: Option<&[u8]>, subset_tag: &str) -> (Vec<u8>, String) {
    let family = src_name
        .and_then(|t| extract_name_string(t, 1))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "SubsetFont".to_string());
    let subfamily = src_name
        .and_then(|t| extract_name_string(t, 2))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Regular".to_string());
    let raw_ps = src_name
        .and_then(|t| extract_name_string(t, 6))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| sanitize_ps_name(&family));
    let ps_clean = sanitize_ps_name(&raw_ps);
    let tagged_ps = format!("{subset_tag}+{ps_clean}");
    let full_name = format!("{family} {subfamily}");
    let unique_id = format!("hwp2x-subset-{tagged_ps}");
    let version = "Version 1.000".to_string();

    let entries: [(u16, &str); 6] = [
        (1, &family),
        (2, &subfamily),
        (3, &unique_id),
        (4, &full_name),
        (5, &version),
        (6, &tagged_ps),
    ];

    let mut string_storage = Vec::new();
    let mut records: Vec<(u16, u16, u16)> = Vec::with_capacity(entries.len());
    for &(name_id, text) in &entries {
        let offset = string_storage.len() as u16;
        let encoded = encode_utf16_be(text);
        let len = encoded.len() as u16;
        string_storage.extend_from_slice(&encoded);
        records.push((name_id, len, offset));
    }

    let count = records.len() as u16;
    let string_offset = 6 + count * 12;
    let mut out = Vec::with_capacity(usize::from(string_offset) + string_storage.len());
    out.extend_from_slice(&0u16.to_be_bytes()); // format 0
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&string_offset.to_be_bytes());

    for (name_id, len, off) in records {
        out.extend_from_slice(&3u16.to_be_bytes()); // platformID: Windows
        out.extend_from_slice(&1u16.to_be_bytes()); // encodingID: Unicode BMP
        out.extend_from_slice(&0x0409u16.to_be_bytes()); // languageID: en-US
        out.extend_from_slice(&name_id.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
    }
    out.extend_from_slice(&string_storage);

    (out, tagged_ps)
}

fn sanitize_ps_name(s: &str) -> String {
    let clean: String = s
        .chars()
        .filter(|&c| {
            c.is_ascii_graphic()
                && !matches!(c, '[' | ']' | '(' | ')' | '{' | '}' | '<' | '>' | '/' | '%')
        })
        .take(56)
        .collect();
    if clean.is_empty() {
        "SubsetFont".to_string()
    } else {
        clean
    }
}

fn encode_utf16_be(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn extract_name_string(table: &[u8], target_name_id: u16) -> Option<String> {
    if table.len() < 6 {
        return None;
    }
    let count = usize::from(read_u16_be(table, 2)?);
    let storage_off = usize::from(read_u16_be(table, 4)?);
    if storage_off > table.len() {
        return None;
    }

    let mut fallback_mac: Option<String> = None;
    for i in 0..count {
        let rec = 6 + i * 12;
        if rec + 12 > table.len() {
            break;
        }
        let platform = read_u16_be(table, rec)?;
        let encoding = read_u16_be(table, rec + 2)?;
        let lang = read_u16_be(table, rec + 4)?;
        let name_id = read_u16_be(table, rec + 6)?;
        if name_id != target_name_id {
            continue;
        }
        let len = usize::from(read_u16_be(table, rec + 8)?);
        let off = usize::from(read_u16_be(table, rec + 10)?);
        let start = storage_off.checked_add(off)?;
        let end = start.checked_add(len)?;
        let bytes = table.get(start..end)?;

        if (platform == 3 && (encoding == 1 || encoding == 10)) || platform == 0 {
            let mut u16s = Vec::with_capacity(bytes.len() / 2);
            for &c in bytes.as_chunks::<2>().0 {
                u16s.push(u16::from_be_bytes(c));
            }
            let decoded = String::from_utf16_lossy(&u16s);
            if platform == 3 && lang == 0x0409 {
                return Some(decoded);
            }
            if fallback_mac.is_none() {
                fallback_mac = Some(decoded);
            }
        } else if platform == 1 && encoding == 0 && fallback_mac.is_none() {
            fallback_mac = Some(bytes.iter().map(|&b| b as char).collect());
        }
    }
    fallback_mac
}

/// Rebuild `OS/2` table preserving typographic/Win metrics and updating `usFirstCharIndex` / `usLastCharIndex`.
pub fn rebuild_os2(
    src_os2: Option<&[u8]>,
    unicode_to_new_gid: &BTreeMap<u32, u16>,
    ascender: i16,
    descender: i16,
    units_per_em: u16,
) -> Vec<u8> {
    let (first_cp, last_cp) = if let (Some(&first), Some(&last)) = (
        unicode_to_new_gid.keys().next(),
        unicode_to_new_gid.keys().next_back(),
    ) {
        (first.min(0xFFFF) as u16, last.min(0xFFFF) as u16)
    } else {
        (0x0020u16, 0x0020u16)
    };

    if let Some(src) = src_os2
        && src.len() >= 78
    {
        let mut os2 = src.to_vec();
        os2[64..66].copy_from_slice(&first_cp.to_be_bytes());
        os2[66..68].copy_from_slice(&last_cp.to_be_bytes());
        return os2;
    }

    // Synthesize minimal 78-byte OS/2 v0 table when source lacks OS/2
    let mut os2 = vec![0u8; 78];
    let avg_w = (units_per_em / 2) as i16;
    os2[2..4].copy_from_slice(&avg_w.to_be_bytes()); // xAvgCharWidth
    os2[4..6].copy_from_slice(&400u16.to_be_bytes()); // usWeightClass
    os2[6..8].copy_from_slice(&5u16.to_be_bytes()); // usWidthClass
    os2[62..64].copy_from_slice(&0x0040u16.to_be_bytes()); // fsSelection = REGULAR
    os2[64..66].copy_from_slice(&first_cp.to_be_bytes());
    os2[66..68].copy_from_slice(&last_cp.to_be_bytes());
    os2[68..70].copy_from_slice(&ascender.to_be_bytes()); // sTypoAscender
    os2[70..72].copy_from_slice(&descender.to_be_bytes()); // sTypoDescender
    let win_asc = ascender.max(0) as u16;
    let win_desc = descender.unsigned_abs();
    os2[74..76].copy_from_slice(&win_asc.to_be_bytes());
    os2[76..78].copy_from_slice(&win_desc.to_be_bytes());
    os2
}

/// Rebuild canonical 32-byte `post` Format `3.0` (`0x00030000`) table (zero glyph names).
pub fn rebuild_post(src_post: Option<&[u8]>) -> Vec<u8> {
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes()); // version 3.0
    if let Some(src) = src_post
        && src.len() >= 16
    {
        post[4..16].copy_from_slice(&src[4..16]);
    }
    post
}
