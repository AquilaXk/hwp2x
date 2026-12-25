//! OpenType `cmap` table parser supporting Format 4 (BMP binary search),
//! Format 12 (32-bit UCS-4 full Unicode), and Format 14 (Unicode Variation Selectors).

/// Parsed zero-copy OpenType `cmap` accessor.
#[derive(Debug, Clone, Copy)]
pub struct CmapTable<'a> {
    data: &'a [u8],
    format4_off: Option<usize>,
    format12_off: Option<usize>,
    format14_off: Option<usize>,
}

impl<'a> CmapTable<'a> {
    /// Parse an SFNT `cmap` table slice, selecting best Format 12, Format 4, and Format 14 subtables.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let num_tables = usize::from(read_u16(data, 2)?);

        let mut format4_off = None;
        let mut format12_off = None;
        let mut format14_off = None;
        let mut best_f4_pri = 0u8;
        let mut best_f12_pri = 0u8;

        for i in 0..num_tables {
            let rec = 4 + i * 8;
            let (Some(platform), Some(encoding), Some(sub_off)) = (
                read_u16(data, rec),
                read_u16(data, rec + 2),
                read_u32(data, rec + 4),
            ) else {
                break;
            };
            let sub_off = sub_off as usize;
            let Some(format) = read_u16(data, sub_off) else {
                continue;
            };
            match format {
                12 => {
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
                }
                4 => {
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
                14 if (platform == 0 && encoding == 5) || format14_off.is_none() => {
                    format14_off = Some(sub_off);
                }
                _ => {}
            }
        }

        Some(Self {
            data,
            format4_off,
            format12_off,
            format14_off,
        })
    }

    /// Map a Unicode scalar value to a glyph ID, returning `0` (`.notdef`) on miss.
    #[inline]
    pub fn lookup(&self, ch: char) -> u16 {
        self.lookup_u32(ch as u32)
    }

    /// Map a 32-bit Unicode scalar value to a glyph ID (`0` on miss).
    #[inline]
    pub fn lookup_u32(&self, cp: u32) -> u16 {
        if let Some(off) = self.format12_off
            && let Some(gid) = lookup_format12(self.data, off, cp)
        {
            return gid;
        }
        if cp <= 0xFFFF
            && let Some(off) = self.format4_off
            && let Some(gid) = lookup_format4(self.data, off, cp as u16)
        {
            return gid;
        }
        0
    }

    /// Resolve a Unicode Variation Sequence `(base, variation_selector)` via `cmap` Format 14.
    ///
    /// Returns:
    /// - `Some(gid)` if a non-default UVS mapping overrides the glyph ID, or if a default UVS
    ///   entry explicitly covers `base` (in which case `self.lookup(base)` is returned).
    /// - `None` if no Format 14 subtable or matching variation sequence exists.
    pub fn lookup_variation(&self, base: char, variation_selector: char) -> Option<u16> {
        let sub_off = self.format14_off?;
        let vs = variation_selector as u32;
        let cp = base as u32;

        let num_records = read_u32(self.data, sub_off + 6)? as usize;
        let records_start = sub_off.checked_add(10)?;
        let records_end = records_start.checked_add(num_records.checked_mul(11)?)?;
        if records_end > self.data.len() {
            return None;
        }

        // Binary search varSelectorRecords (each 11 bytes: uint24 varSelector, u32 defaultOff, u32 nonDefaultOff)
        let mut lo = 0usize;
        let mut hi = num_records;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = records_start + mid * 11;
            let rec_vs = read_u24(self.data, rec)?;
            if vs < rec_vs {
                hi = mid;
            } else if vs > rec_vs {
                lo = mid + 1;
            } else {
                let default_off = read_u32(self.data, rec + 3)? as usize;
                let non_default_off = read_u32(self.data, rec + 7)? as usize;

                // 1. Check Non-Default UVS table first (explicit GID override)
                if non_default_off != 0
                    && let Some(override_gid) =
                        lookup_non_default_uvs(self.data, sub_off.checked_add(non_default_off)?, cp)
                {
                    return Some(override_gid);
                }

                // 2. Check Default UVS ranges (use base glyph from primary cmap)
                if default_off != 0
                    && lookup_default_uvs(self.data, sub_off.checked_add(default_off)?, cp)
                {
                    return Some(self.lookup_u32(cp));
                }

                return None;
            }
        }
        None
    }

    /// Returns true if `ch` is a Unicode Variation Selector (VS1–VS16 or Ideographic VS17–VS256).
    #[inline]
    pub fn is_variation_selector(ch: char) -> bool {
        matches!(ch as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF | 0x180B..=0x180D)
    }

    /// Returns true if a Format 14 UVS subtable is present.
    #[inline]
    pub fn has_format14(&self) -> bool {
        self.format14_off.is_some()
    }
}

fn lookup_format12(data: &[u8], sub_off: usize, cp: u32) -> Option<u16> {
    let num_groups = read_u32(data, sub_off + 12)? as usize;
    let groups_start = sub_off.checked_add(16)?;
    let groups_end = groups_start.checked_add(num_groups.checked_mul(12)?)?;
    if groups_end > data.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = num_groups;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let g = groups_start + mid * 12;
        let start_cp = read_u32(data, g)?;
        let end_cp = read_u32(data, g + 4)?;
        if cp < start_cp {
            hi = mid;
        } else if cp > end_cp {
            lo = mid + 1;
        } else {
            let start_gid = read_u32(data, g + 8)?;
            let gid = start_gid.checked_add(cp - start_cp)?;
            return u16::try_from(gid).ok();
        }
    }
    None
}

fn lookup_format4(data: &[u8], sub_off: usize, cp: u16) -> Option<u16> {
    let seg_count_x2 = usize::from(read_u16(data, sub_off + 6)?);
    if seg_count_x2 < 2 || seg_count_x2 % 2 != 0 {
        return None;
    }
    let seg_count = seg_count_x2 / 2;
    let end_codes_off = sub_off + 14;
    let start_codes_off = end_codes_off + seg_count_x2 + 2;
    let id_delta_off = start_codes_off + seg_count_x2;
    let id_range_off = id_delta_off + seg_count_x2;
    if id_range_off + seg_count_x2 > data.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = seg_count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let end_code = read_u16(data, end_codes_off + mid * 2)?;
        if cp > end_code {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= seg_count {
        return None;
    }
    let start_code = read_u16(data, start_codes_off + lo * 2)?;
    if cp < start_code {
        return None;
    }
    let id_delta = read_i16(data, id_delta_off + lo * 2)?;
    let range_pos = id_range_off + lo * 2;
    let id_range_offset = read_u16(data, range_pos)?;
    if id_range_offset == 0 {
        Some((i32::from(cp) + i32::from(id_delta)) as u16)
    } else {
        let glyph_idx_off =
            range_pos + usize::from(id_range_offset) + usize::from(cp - start_code) * 2;
        let raw_gid = read_u16(data, glyph_idx_off)?;
        if raw_gid == 0 {
            Some(0)
        } else {
            Some((i32::from(raw_gid) + i32::from(id_delta)) as u16)
        }
    }
}

fn lookup_default_uvs(data: &[u8], off: usize, cp: u32) -> bool {
    let Some(num_ranges) = read_u32(data, off).map(|n| n as usize) else {
        return false;
    };
    let start = match off.checked_add(4) {
        Some(s) => s,
        None => return false,
    };
    let end = match num_ranges.checked_mul(4).and_then(|n| start.checked_add(n)) {
        Some(e) if e <= data.len() => e,
        _ => return false,
    };
    let _ = end;

    let mut lo = 0usize;
    let mut hi = num_ranges;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let rec = start + mid * 4;
        let Some(start_cp) = read_u24(data, rec) else {
            return false;
        };
        let add_count = u32::from(data[rec + 3]);
        let end_cp = start_cp + add_count;
        if cp < start_cp {
            hi = mid;
        } else if cp > end_cp {
            lo = mid + 1;
        } else {
            return true;
        }
    }
    false
}

fn lookup_non_default_uvs(data: &[u8], off: usize, cp: u32) -> Option<u16> {
    let num_mappings = read_u32(data, off)? as usize;
    let start = off.checked_add(4)?;
    let end = start.checked_add(num_mappings.checked_mul(5)?)?;
    if end > data.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = num_mappings;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let rec = start + mid * 5;
        let rec_cp = read_u24(data, rec)?;
        if cp < rec_cp {
            hi = mid;
        } else if cp > rec_cp {
            lo = mid + 1;
        } else {
            return read_u16(data, rec + 3);
        }
    }
    None
}

#[inline]
fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let s = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_i16(buf: &[u8], off: usize) -> Option<i16> {
    let s = buf.get(off..off.checked_add(2)?)?;
    Some(i16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_u24(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(3)?)?;
    Some((u32::from(s[0]) << 16) | (u32::from(s[1]) << 8) | u32::from(s[2]))
}

#[inline]
fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
