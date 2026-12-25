//! Glyph reachability, `cmap` codepoint lookup, `loca` offset resolution,
//! and BFS composite-glyph transitive closure with dense GID remapping.

use super::sfnt::{SubsetError, read_i16_be, read_u16_be, read_u32_be};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

// Composite glyph flags (TrueType `glyf` specification).
pub const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
pub const WE_HAVE_A_SCALE: u16 = 0x0008;
pub const MORE_COMPONENTS: u16 = 0x0020;
pub const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
pub const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
pub const WE_HAVE_INSTRUCTIONS: u16 = 0x0100;

/// Maximum composite nesting depth guard against adversarial/cyclic fonts.
const MAX_COMPOSITE_DEPTH: u8 = 32;

/// Parsed `loca` glyph byte-offset table (length `num_glyphs + 1`).
#[derive(Debug, Clone)]
pub struct LocaOffsets {
    pub offsets: Vec<usize>,
}

impl LocaOffsets {
    /// Parse TrueType `loca` table (`index_to_loc_format`: `0` = short `u16*2`, `1` = long `u32`).
    pub fn parse(
        loca: &[u8],
        num_glyphs: u16,
        index_to_loc_format: i16,
        glyf_len: usize,
    ) -> Result<Self, SubsetError> {
        let count = usize::from(num_glyphs) + 1;
        let mut offsets = Vec::with_capacity(count);
        match index_to_loc_format {
            0 => {
                if loca.len() < count * 2 {
                    return Err(SubsetError::MalformedTable("loca"));
                }
                for i in 0..count {
                    let raw =
                        read_u16_be(loca, i * 2).ok_or(SubsetError::MalformedTable("loca"))?;
                    let off = usize::from(raw) * 2;
                    if off > glyf_len {
                        return Err(SubsetError::MalformedTable("loca"));
                    }
                    offsets.push(off);
                }
            }
            1 => {
                if loca.len() < count * 4 {
                    return Err(SubsetError::MalformedTable("loca"));
                }
                for i in 0..count {
                    let off = read_u32_be(loca, i * 4).ok_or(SubsetError::MalformedTable("loca"))?
                        as usize;
                    if off > glyf_len {
                        return Err(SubsetError::MalformedTable("loca"));
                    }
                    offsets.push(off);
                }
            }
            _ => return Err(SubsetError::MalformedTable("head")),
        }
        Ok(Self { offsets })
    }

    /// Return the raw `glyf` byte slice for `gid`, or empty slice for empty/out-of-range glyphs.
    #[inline]
    pub fn glyph_slice<'a>(&self, glyf: &'a [u8], gid: u16) -> &'a [u8] {
        let idx = usize::from(gid);
        if idx + 1 >= self.offsets.len() {
            return &[];
        }
        let start = self.offsets[idx];
        let end = self.offsets[idx + 1];
        if start >= end || end > glyf.len() {
            return &[];
        }
        &glyf[start..end]
    }
}

/// Deterministic transitive closure and dense GID remapping (`0..K`).
#[derive(Debug, Clone)]
pub struct GlyphClosure {
    /// Original GID -> new dense GID (`0 -> 0` always preserved).
    pub old_to_new: BTreeMap<u16, u16>,
    /// New dense GID -> original GID (strictly ascending).
    pub new_to_old: Vec<u16>,
}

/// Perform BFS composite-glyph transitive closure starting from `seed_gids` (plus `.notdef` GID `0`).
pub fn compute_glyph_closure(
    seed_gids: impl IntoIterator<Item = u16>,
    num_glyphs: u16,
    loca: &LocaOffsets,
    glyf: &[u8],
) -> Result<GlyphClosure, SubsetError> {
    if num_glyphs == 0 {
        return Err(SubsetError::EmptyGlyphSet);
    }

    let mut retained = BTreeSet::new();
    let mut queue: VecDeque<(u16, u8)> = VecDeque::new();

    // Always retain GID 0 (.notdef)
    retained.insert(0u16);
    queue.push_back((0u16, 0));

    for gid in seed_gids {
        if gid < num_glyphs && retained.insert(gid) {
            queue.push_back((gid, 0));
        }
    }

    while let Some((gid, depth)) = queue.pop_front() {
        if depth >= MAX_COMPOSITE_DEPTH {
            continue;
        }
        let data = loca.glyph_slice(glyf, gid);
        if data.len() < 10 {
            continue;
        }
        let num_contours = match read_i16_be(data, 0) {
            Some(v) => v,
            None => continue,
        };
        if num_contours >= 0 {
            continue;
        }

        // Composite glyph: walk component entries starting at offset 10
        let mut pos = 10usize;
        while let Some(flags) = read_u16_be(data, pos) {
            let Some(comp_gid) = read_u16_be(data, pos + 2) else {
                break;
            };
            pos += 4;

            if comp_gid < num_glyphs && retained.insert(comp_gid) {
                queue.push_back((comp_gid, depth + 1));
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

            let next_pos = match pos.checked_add(arg_bytes + transform_bytes) {
                Some(p) if p <= data.len() => p,
                _ => break,
            };
            pos = next_pos;

            if (flags & MORE_COMPONENTS) == 0 {
                break;
            }
        }
    }

    if retained.len() > usize::from(u16::MAX) {
        return Err(SubsetError::TooManyGlyphs);
    }

    let new_to_old: Vec<u16> = retained.into_iter().collect();
    let mut old_to_new = BTreeMap::new();
    for (new_idx, &old_gid) in new_to_old.iter().enumerate() {
        old_to_new.insert(old_gid, new_idx as u16);
    }

    Ok(GlyphClosure {
        old_to_new,
        new_to_old,
    })
}

/// Resolve a set of Unicode scalars against a raw SFNT `cmap` table (supporting Format 12 and Format 4).
pub fn resolve_codepoints_from_cmap(cmap: &[u8], codepoints: &[char]) -> BTreeMap<u32, u16> {
    let mut result = BTreeMap::new();
    if cmap.len() < 4 {
        return result;
    }
    let num_tables = match read_u16_be(cmap, 2) {
        Some(n) => usize::from(n),
        None => return result,
    };

    // Select best subtable: prefer (3,10) Format 12 > (0,4) Format 12 > (0,3) > (3,1) Format 4 > (0,0)
    let mut format12_off: Option<usize> = None;
    let mut format4_off: Option<usize> = None;
    let mut best_f12_pri = 0u8;
    let mut best_f4_pri = 0u8;

    for i in 0..num_tables {
        let rec = 4 + i * 8;
        let (Some(platform), Some(encoding), Some(sub_off)) = (
            read_u16_be(cmap, rec),
            read_u16_be(cmap, rec + 2),
            read_u32_be(cmap, rec + 4),
        ) else {
            break;
        };
        let sub_off = sub_off as usize;
        let Some(format) = read_u16_be(cmap, sub_off) else {
            continue;
        };
        if format == 12 {
            let pri = match (platform, encoding) {
                (3, 10) => 4,
                (0, 4) => 3,
                (0, _) => 2,
                _ => 1,
            };
            if pri > best_f12_pri {
                best_f12_pri = pri;
                format12_off = Some(sub_off);
            }
        } else if format == 4 {
            let pri = match (platform, encoding) {
                (3, 1) => 4,
                (0, 3) => 3,
                (0, _) => 2,
                _ => 1,
            };
            if pri > best_f4_pri {
                best_f4_pri = pri;
                format4_off = Some(sub_off);
            }
        }
    }

    for &ch in codepoints {
        let cp = ch as u32;
        if result.contains_key(&cp) {
            continue;
        }
        let gid = format12_off
            .and_then(|off| lookup_cmap_format12(cmap, off, cp))
            .or_else(|| {
                if cp <= 0xFFFF {
                    format4_off.and_then(|off| lookup_cmap_format4(cmap, off, cp as u16))
                } else {
                    None
                }
            });
        if let Some(g) = gid
            && g != 0
        {
            result.insert(cp, g);
        }
    }

    result
}

fn lookup_cmap_format12(cmap: &[u8], sub_off: usize, cp: u32) -> Option<u16> {
    let num_groups = read_u32_be(cmap, sub_off + 12)? as usize;
    let groups_start = sub_off.checked_add(16)?;
    let groups_end = groups_start.checked_add(num_groups.checked_mul(12)?)?;
    if groups_end > cmap.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = num_groups;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let g = groups_start + mid * 12;
        let start_cp = read_u32_be(cmap, g)?;
        let end_cp = read_u32_be(cmap, g + 4)?;
        if cp < start_cp {
            hi = mid;
        } else if cp > end_cp {
            lo = mid + 1;
        } else {
            let start_gid = read_u32_be(cmap, g + 8)?;
            let gid = start_gid.checked_add(cp - start_cp)?;
            return u16::try_from(gid).ok();
        }
    }
    None
}

fn lookup_cmap_format4(cmap: &[u8], sub_off: usize, cp: u16) -> Option<u16> {
    let seg_count_x2 = usize::from(read_u16_be(cmap, sub_off + 6)?);
    if seg_count_x2 < 2 || seg_count_x2 % 2 != 0 {
        return None;
    }
    let seg_count = seg_count_x2 / 2;
    let end_codes_off = sub_off + 14;
    let start_codes_off = end_codes_off + seg_count_x2 + 2;
    let id_delta_off = start_codes_off + seg_count_x2;
    let id_range_off = id_delta_off + seg_count_x2;
    if id_range_off + seg_count_x2 > cmap.len() {
        return None;
    }

    // Binary search on endCode
    let mut lo = 0usize;
    let mut hi = seg_count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let end_code = read_u16_be(cmap, end_codes_off + mid * 2)?;
        if cp > end_code {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= seg_count {
        return None;
    }
    let start_code = read_u16_be(cmap, start_codes_off + lo * 2)?;
    if cp < start_code {
        return None;
    }
    let id_delta = read_i16_be(cmap, id_delta_off + lo * 2)?;
    let range_pos = id_range_off + lo * 2;
    let id_range_offset = read_u16_be(cmap, range_pos)?;
    if id_range_offset == 0 {
        Some((cp as i32 + i32::from(id_delta)) as u16)
    } else {
        let glyph_idx_off =
            range_pos + usize::from(id_range_offset) + usize::from(cp - start_code) * 2;
        let raw_gid = read_u16_be(cmap, glyph_idx_off)?;
        if raw_gid == 0 {
            Some(0)
        } else {
            Some((i32::from(raw_gid) + i32::from(id_delta)) as u16)
        }
    }
}
