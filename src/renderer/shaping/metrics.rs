//! OpenType horizontal (`hhea`/`hmtx`), vertical (`vhea`/`vmtx`/`VORG`),
//! and legacy `kern` Format 0 binary-search metrics parsers.

/// Parsed zero-copy font metrics accessor (`head`, `hhea`, `hmtx`, `vhea`, `vmtx`, `VORG`, `kern`).
#[derive(Debug, Clone, Copy)]
pub struct FontMetricsTable<'a> {
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub num_glyphs: u16,
    hmtx: Option<(&'a [u8], u16)>,
    vmtx: Option<(&'a [u8], u16)>,
    vorg: Option<&'a [u8]>,
    kern: Option<&'a [u8]>,
}

impl<'a> FontMetricsTable<'a> {
    /// Construct from raw SFNT table slices.
    #[allow(clippy::too_many_arguments)]
    pub fn parse(
        head: Option<&'a [u8]>,
        maxp: Option<&'a [u8]>,
        hhea: Option<&'a [u8]>,
        hmtx: Option<&'a [u8]>,
        vhea: Option<&'a [u8]>,
        vmtx: Option<&'a [u8]>,
        vorg: Option<&'a [u8]>,
        kern: Option<&'a [u8]>,
    ) -> Self {
        let raw_upem = head.and_then(|h| read_u16(h, 18)).unwrap_or(1000);
        let units_per_em = if (16..=16384).contains(&raw_upem) {
            raw_upem
        } else {
            1000
        };
        let num_glyphs = maxp.and_then(|m| read_u16(m, 4)).unwrap_or(0);
        let ascender = hhea.and_then(|h| read_i16(h, 4)).unwrap_or(800);
        let descender = hhea.and_then(|h| read_i16(h, 6)).unwrap_or(-200);
        let line_gap = hhea.and_then(|h| read_i16(h, 8)).unwrap_or(0);

        let hmtx_pair = match (hhea.and_then(|h| read_u16(h, 34)), hmtx) {
            (Some(n), Some(data)) if n > 0 && data.len() >= usize::from(n) * 4 => Some((data, n)),
            _ => None,
        };
        let vmtx_pair = match (vhea.and_then(|v| read_u16(v, 34)), vmtx) {
            (Some(n), Some(data)) if n > 0 && data.len() >= usize::from(n) * 4 => Some((data, n)),
            _ => None,
        };

        Self {
            units_per_em,
            ascender,
            descender,
            line_gap,
            num_glyphs,
            hmtx: hmtx_pair,
            vmtx: vmtx_pair,
            vorg,
            kern,
        }
    }

    /// Horizontal advance width in design units (`hmtx`), clamping out-of-range GIDs to `last_advance_width`.
    #[inline]
    pub fn hor_advance(&self, gid: u16) -> u16 {
        let Some((data, num_hmetrics)) = self.hmtx else {
            return self.units_per_em / 2;
        };
        let idx = usize::from(gid).min(usize::from(num_hmetrics - 1));
        read_u16(data, idx * 4).unwrap_or(self.units_per_em / 2)
    }

    /// Horizontal left side bearing in design units (`hmtx`).
    #[inline]
    pub fn hor_lsb(&self, gid: u16) -> i16 {
        let Some((data, num_hmetrics)) = self.hmtx else {
            return 0;
        };
        let g = usize::from(gid);
        let n = usize::from(num_hmetrics);
        if g < n {
            read_i16(data, g * 4 + 2).unwrap_or(0)
        } else {
            let off = n * 4 + (g - n) * 2;
            read_i16(data, off).unwrap_or(0)
        }
    }

    /// Vertical advance height in design units (`vmtx`), synthesizing `ascender - descender`
    /// (or `units_per_em`) when `vmtx` is absent.
    #[inline]
    pub fn ver_advance(&self, gid: u16) -> u16 {
        if let Some((data, num_vmetrics)) = self.vmtx {
            let idx = usize::from(gid).min(usize::from(num_vmetrics - 1));
            if let Some(adv) = read_u16(data, idx * 4) {
                return adv;
            }
        }
        let synth = i32::from(self.ascender) - i32::from(self.descender);
        if synth > 0 {
            synth.min(i32::from(u16::MAX)) as u16
        } else {
            self.units_per_em
        }
    }

    /// Vertical top side bearing in design units (`vmtx`).
    #[inline]
    pub fn ver_tsb(&self, gid: u16) -> i16 {
        let Some((data, num_vmetrics)) = self.vmtx else {
            return 0;
        };
        let g = usize::from(gid);
        let n = usize::from(num_vmetrics);
        if g < n {
            read_i16(data, g * 4 + 2).unwrap_or(0)
        } else {
            let off = n * 4 + (g - n) * 2;
            read_i16(data, off).unwrap_or(0)
        }
    }

    /// CFF `VORG` vertical origin Y coordinate in design units (O(log N) binary search).
    pub fn vert_origin_y(&self, gid: u16) -> Option<i16> {
        let data = self.vorg?;
        if data.len() < 8 {
            return None;
        }
        let default_y = read_i16(data, 4)?;
        let count = usize::from(read_u16(data, 6)?);
        let start = 8usize;
        if start + count * 4 > data.len() {
            return Some(default_y);
        }

        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = start + mid * 4;
            let rec_gid = read_u16(data, rec)?;
            if gid < rec_gid {
                hi = mid;
            } else if gid > rec_gid {
                lo = mid + 1;
            } else {
                return read_i16(data, rec + 2);
            }
        }
        Some(default_y)
    }

    /// Returns true if the font has a `vmtx` table.
    #[inline]
    pub fn has_vmtx(&self) -> bool {
        self.vmtx.is_some()
    }

    /// Legacy `kern` table Format 0 binary-search horizontal pair kerning (design units).
    /// Supports both Microsoft OpenType `kern` v0 and Apple AAT `kern` v1 Format 0 subtables.
    pub fn legacy_kern(&self, left_gid: u16, right_gid: u16) -> i16 {
        let Some(data) = self.kern else {
            return 0;
        };
        if data.len() < 4 {
            return 0;
        }
        let target_key = (u32::from(left_gid) << 16) | u32::from(right_gid);
        let version = read_u16(data, 0).unwrap_or(0xFFFF);

        if version == 0 {
            // Microsoft OpenType kern table v0: header is 4 bytes (version: u16, nTables: u16)
            let n_tables = usize::from(read_u16(data, 2).unwrap_or(0));
            let mut pos = 4usize;
            let mut total = 0i32;
            for _ in 0..n_tables {
                let (Some(_sub_ver), Some(len), Some(coverage)) = (
                    read_u16(data, pos),
                    read_u16(data, pos + 2).map(usize::from),
                    read_u16(data, pos + 4),
                ) else {
                    break;
                };
                if len < 6 || pos + len > data.len() {
                    break;
                }
                let format = (coverage >> 8) as u8;
                let horizontal = (coverage & 0x0001) != 0;
                let minimum = (coverage & 0x0002) != 0;
                let cross_stream = (coverage & 0x0004) != 0;
                let override_val = (coverage & 0x0008) != 0;

                if format == 0
                    && horizontal
                    && !minimum
                    && !cross_stream
                    && let Some(v) = lookup_kern_format0(&data[pos + 6..pos + len], target_key)
                {
                    if override_val {
                        total = i32::from(v);
                    } else {
                        total += i32::from(v);
                    }
                }
                pos += len;
            }
            return total.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        }

        // Apple AAT kern table v1 (0x00010000): header is 8 bytes (version: u32, nTables: u32)
        if read_u32(data, 0) == Some(0x0001_0000) && data.len() >= 8 {
            let n_tables = read_u32(data, 4).unwrap_or(0) as usize;
            let mut pos = 8usize;
            let mut total = 0i32;
            for _ in 0..n_tables {
                let (Some(len), Some(coverage)) = (
                    read_u32(data, pos).map(|v| v as usize),
                    read_u16(data, pos + 4),
                ) else {
                    break;
                };
                if len < 8 || pos + len > data.len() {
                    break;
                }
                let format = (coverage & 0x00FF) as u8;
                let vertical = (coverage & 0x8000) != 0;
                let cross_stream = (coverage & 0x4000) != 0;
                if format == 0
                    && !vertical
                    && !cross_stream
                    && let Some(v) = lookup_kern_format0(&data[pos + 8..pos + len], target_key)
                {
                    total += i32::from(v);
                }
                pos += len;
            }
            return total.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        }

        0
    }
}

fn lookup_kern_format0(subtable: &[u8], target_key: u32) -> Option<i16> {
    if subtable.len() < 8 {
        return None;
    }
    let n_pairs = usize::from(read_u16(subtable, 0)?);
    let pairs_start = 8usize;
    let pairs_end = pairs_start.checked_add(n_pairs.checked_mul(6)?)?;
    if pairs_end > subtable.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = n_pairs;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let rec = pairs_start + mid * 6;
        let key = read_u32(subtable, rec)?;
        if target_key < key {
            hi = mid;
        } else if target_key > key {
            lo = mid + 1;
        } else {
            return read_i16(subtable, rec + 4);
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
fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
