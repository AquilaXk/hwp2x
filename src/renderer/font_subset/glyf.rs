//! TrueType `glyf` & `loca` subsetting with composite component GID remapping,
//! optional TrueType bytecode instruction stripping, 4-byte record padding,
//! and automatic short (`u16`) vs long (`u32`) `loca` selection.

use super::closure::{
    ARG_1_AND_2_ARE_WORDS, GlyphClosure, LocaOffsets, MORE_COMPONENTS, WE_HAVE_A_SCALE,
    WE_HAVE_A_TWO_BY_TWO, WE_HAVE_AN_X_AND_Y_SCALE, WE_HAVE_INSTRUCTIONS,
};
use super::sfnt::{SubsetError, read_i16_be, read_u16_be};
use std::collections::BTreeMap;

/// Per-glyph bounding box extracted during `glyf` assembly (for `hhea` metrics recomputation).
#[derive(Debug, Clone, Copy, Default)]
pub struct GlyphBBox {
    pub is_empty: bool,
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
}

/// Reconstructed `glyf` + `loca` tables and derived metadata.
#[derive(Debug, Clone)]
pub struct RebuiltGlyfLoca {
    pub glyf: Vec<u8>,
    pub loca: Vec<u8>,
    /// `0` for short `u16` half-offsets, `1` for long `u32` byte offsets.
    pub index_to_loc_format: i16,
    pub bboxes: Vec<GlyphBBox>,
}

/// Rebuild `glyf` and `loca` tables for dense remapped GIDs `0..K`.
pub fn rebuild_glyf_and_loca(
    src_glyf: &[u8],
    src_loca: &LocaOffsets,
    closure: &GlyphClosure,
    strip_hints: bool,
) -> Result<RebuiltGlyfLoca, SubsetError> {
    let glyph_count = closure.new_to_old.len();
    let mut out_glyf = Vec::with_capacity(src_glyf.len().min(glyph_count * 96));
    let mut loca_offsets = Vec::with_capacity(glyph_count + 1);
    let mut bboxes = Vec::with_capacity(glyph_count);

    for &old_gid in &closure.new_to_old {
        loca_offsets.push(out_glyf.len());
        let raw = src_loca.glyph_slice(src_glyf, old_gid);
        if raw.is_empty() {
            bboxes.push(GlyphBBox {
                is_empty: true,
                ..GlyphBBox::default()
            });
            continue;
        }
        if raw.len() < 10 {
            return Err(SubsetError::MalformedTable("glyf"));
        }

        let num_contours = read_i16_be(raw, 0).ok_or(SubsetError::MalformedTable("glyf"))?;
        let x_min = read_i16_be(raw, 2).ok_or(SubsetError::MalformedTable("glyf"))?;
        let y_min = read_i16_be(raw, 4).ok_or(SubsetError::MalformedTable("glyf"))?;
        let x_max = read_i16_be(raw, 6).ok_or(SubsetError::MalformedTable("glyf"))?;
        let y_max = read_i16_be(raw, 8).ok_or(SubsetError::MalformedTable("glyf"))?;
        bboxes.push(GlyphBBox {
            is_empty: false,
            x_min,
            y_min,
            x_max,
            y_max,
        });

        if num_contours >= 0 {
            write_simple_glyph(&mut out_glyf, raw, num_contours as usize, strip_hints)?;
        } else {
            write_composite_glyph(&mut out_glyf, raw, &closure.old_to_new, strip_hints)?;
        }

        // Pad every non-empty glyph record to a 4-byte boundary (ensures even offsets for short loca too).
        let pad = (4 - (out_glyf.len() % 4)) % 4;
        out_glyf.resize(out_glyf.len() + pad, 0);
    }

    // Final sentinel offset
    loca_offsets.push(out_glyf.len());

    // Auto-select short (16-bit half-offsets) vs long (32-bit offsets) loca format
    let can_use_short = out_glyf.len() <= 131_070 && loca_offsets.iter().all(|&o| o % 2 == 0);
    let (index_to_loc_format, loca) = if can_use_short {
        let mut buf = Vec::with_capacity(loca_offsets.len() * 2);
        for &off in &loca_offsets {
            buf.extend_from_slice(&((off / 2) as u16).to_be_bytes());
        }
        (0i16, buf)
    } else {
        let mut buf = Vec::with_capacity(loca_offsets.len() * 4);
        for &off in &loca_offsets {
            buf.extend_from_slice(&(off as u32).to_be_bytes());
        }
        (1i16, buf)
    };

    Ok(RebuiltGlyfLoca {
        glyf: out_glyf,
        loca,
        index_to_loc_format,
        bboxes,
    })
}

fn write_simple_glyph(
    out: &mut Vec<u8>,
    raw: &[u8],
    num_contours: usize,
    strip_hints: bool,
) -> Result<(), SubsetError> {
    if !strip_hints {
        out.extend_from_slice(raw);
        return Ok(());
    }

    // Simple glyph layout:
    //   [0..10]: header
    //   [10 .. 10 + 2*num_contours]: endPtsOfContours
    //   [instr_len_off .. instr_len_off + 2]: instructionLength
    //   [instr_start .. instr_start + instructionLength]: instructions
    //   [rest..]: flags + xCoordinates + yCoordinates
    let instr_len_off = 10usize
        .checked_add(num_contours * 2)
        .ok_or(SubsetError::MalformedTable("glyf"))?;
    let Some(instr_len) = read_u16_be(raw, instr_len_off) else {
        // Degenerate simple glyph with no instruction field; copy verbatim
        out.extend_from_slice(raw);
        return Ok(());
    };
    let rest_off = instr_len_off + 2 + usize::from(instr_len);
    if rest_off > raw.len() {
        out.extend_from_slice(raw);
        return Ok(());
    }
    out.extend_from_slice(&raw[..instr_len_off]);
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&raw[rest_off..]);
    Ok(())
}

fn write_composite_glyph(
    out: &mut Vec<u8>,
    raw: &[u8],
    old_to_new: &BTreeMap<u16, u16>,
    strip_hints: bool,
) -> Result<(), SubsetError> {
    // Copy 10-byte composite header
    out.extend_from_slice(&raw[..10]);
    let mut pos = 10usize;
    let mut had_instructions = false;

    while let Some(mut flags) = read_u16_be(raw, pos) {
        let Some(old_comp_gid) = read_u16_be(raw, pos + 2) else {
            break;
        };
        let new_comp_gid = *old_to_new.get(&old_comp_gid).unwrap_or(&0u16);
        if (flags & WE_HAVE_INSTRUCTIONS) != 0 {
            had_instructions = true;
            if strip_hints {
                flags &= !WE_HAVE_INSTRUCTIONS;
            }
        }

        let arg_bytes = if (flags & ARG_1_AND_2_ARE_WORDS) != 0 {
            4usize
        } else {
            2usize
        };
        let transform_bytes = if (flags & WE_HAVE_A_SCALE) != 0 {
            2usize
        } else if (flags & WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
            4usize
        } else if (flags & WE_HAVE_A_TWO_BY_TWO) != 0 {
            8usize
        } else {
            0usize
        };

        let tail_start = pos + 4;
        let tail_end = tail_start
            .checked_add(arg_bytes + transform_bytes)
            .ok_or(SubsetError::MalformedTable("glyf"))?;
        if tail_end > raw.len() {
            return Err(SubsetError::MalformedTable("glyf"));
        }

        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&new_comp_gid.to_be_bytes());
        out.extend_from_slice(&raw[tail_start..tail_end]);
        pos = tail_end;

        if (flags & MORE_COMPONENTS) == 0 {
            break;
        }
    }

    if !strip_hints && had_instructions && pos < raw.len() {
        out.extend_from_slice(&raw[pos..]);
    }
    Ok(())
}
