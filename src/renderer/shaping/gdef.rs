//! OpenType `GDEF` table parser (v1.0 / v1.2 / v1.3) and shared O(log N)
//! `Coverage` (Format 1 & 2) and `ClassDef` (Format 1 & 2) tables used across `GDEF`/`GSUB`/`GPOS`.

// OpenType LookupFlag bit masks
pub const LOOKUP_FLAG_RIGHT_TO_LEFT: u16 = 0x0001;
pub const LOOKUP_FLAG_IGNORE_BASE_GLYPHS: u16 = 0x0002;
pub const LOOKUP_FLAG_IGNORE_LIGATURES: u16 = 0x0004;
pub const LOOKUP_FLAG_IGNORE_MARKS: u16 = 0x0008;
pub const LOOKUP_FLAG_USE_MARK_FILTERING_SET: u16 = 0x0010;
pub const LOOKUP_FLAG_MARK_ATTACHMENT_TYPE_MASK: u16 = 0xFF00;

/// OpenType `GDEF` GlyphClassDef values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum GlyphClass {
    Unknown = 0,
    Base = 1,
    Ligature = 2,
    Mark = 3,
    Component = 4,
}

impl GlyphClass {
    #[inline]
    pub fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::Base,
            2 => Self::Ligature,
            3 => Self::Mark,
            4 => Self::Component,
            _ => Self::Unknown,
        }
    }
}

/// Zero-copy OpenType `GDEF` parser.
#[derive(Debug, Clone, Copy, Default)]
pub struct GdefTable<'a> {
    data: &'a [u8],
    glyph_class_def: Option<ClassDef<'a>>,
    mark_attach_class_def: Option<ClassDef<'a>>,
    mark_glyph_sets_off: Option<usize>,
}

impl<'a> GdefTable<'a> {
    /// Parse an OpenType `GDEF` table (v1.0, v1.2, v1.3). Returns empty default on malformed header.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 12 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let minor = read_u16(data, 2)?;
        if major != 1 {
            return None;
        }
        let glyph_class_off = usize::from(read_u16(data, 4)?);
        let mark_attach_off = usize::from(read_u16(data, 10)?);
        let mark_glyph_sets_off = if minor >= 2 && data.len() >= 14 {
            let off = usize::from(read_u16(data, 12)?);
            (off != 0 && off < data.len()).then_some(off)
        } else {
            None
        };

        let glyph_class_def = (glyph_class_off != 0 && glyph_class_off < data.len())
            .then(|| ClassDef::parse(&data[glyph_class_off..]))
            .flatten();
        let mark_attach_class_def = (mark_attach_off != 0 && mark_attach_off < data.len())
            .then(|| ClassDef::parse(&data[mark_attach_off..]))
            .flatten();

        Some(Self {
            data,
            glyph_class_def,
            mark_attach_class_def,
            mark_glyph_sets_off,
        })
    }

    /// Return the `GDEF` glyph class (`Base`, `Ligature`, `Mark`, `Component`, or `Unknown`).
    #[inline]
    pub fn glyph_class(&self, gid: u16) -> GlyphClass {
        self.glyph_class_def
            .map(|c| GlyphClass::from_u16(c.get(gid)))
            .unwrap_or(GlyphClass::Unknown)
    }

    /// Return the `GDEF` mark attachment class (`0` if unassigned).
    #[inline]
    pub fn mark_attach_class(&self, gid: u16) -> u16 {
        self.mark_attach_class_def.map(|c| c.get(gid)).unwrap_or(0)
    }

    /// Check whether `gid` belongs to `MarkGlyphSetsDef[set_index]`.
    pub fn is_in_mark_glyph_set(&self, set_index: u16, gid: u16) -> bool {
        let Some(off) = self.mark_glyph_sets_off else {
            return false;
        };
        let Some(table) = self.data.get(off..) else {
            return false;
        };
        if table.len() < 4 {
            return false;
        }
        let format = read_u16(table, 0).unwrap_or(0);
        if format != 1 {
            return false;
        }
        let count = read_u16(table, 2).unwrap_or(0);
        if set_index >= count {
            return false;
        }
        let cov_off = match read_u32(table, 4 + usize::from(set_index) * 4) {
            Some(v) => v as usize,
            None => return false,
        };
        let Some(cov_slice) = table.get(cov_off..) else {
            return false;
        };
        Coverage::parse(cov_slice).is_some_and(|cov| cov.get(gid).is_some())
    }

    /// Evaluate OpenType `LookupFlag` filtering rules for `gid`.
    #[inline]
    pub fn should_ignore(
        &self,
        gid: u16,
        lookup_flag: u16,
        mark_filtering_set: Option<u16>,
    ) -> bool {
        let cls = self.glyph_class(gid);
        match cls {
            GlyphClass::Base => (lookup_flag & LOOKUP_FLAG_IGNORE_BASE_GLYPHS) != 0,
            GlyphClass::Ligature => (lookup_flag & LOOKUP_FLAG_IGNORE_LIGATURES) != 0,
            GlyphClass::Mark => {
                if (lookup_flag & LOOKUP_FLAG_IGNORE_MARKS) != 0 {
                    return true;
                }
                let attach_type = (lookup_flag & LOOKUP_FLAG_MARK_ATTACHMENT_TYPE_MASK) >> 8;
                if attach_type != 0 && self.mark_attach_class(gid) != attach_type {
                    return true;
                }
                if (lookup_flag & LOOKUP_FLAG_USE_MARK_FILTERING_SET) != 0
                    && let Some(set_idx) = mark_filtering_set
                    && !self.is_in_mark_glyph_set(set_idx, gid)
                {
                    return true;
                }
                false
            }
            GlyphClass::Component | GlyphClass::Unknown => false,
        }
    }
}

/// Zero-copy OpenType `Coverage` table (Format 1 sorted glyph array & Format 2 glyph ranges).
#[derive(Debug, Clone, Copy)]
pub struct Coverage<'a> {
    data: &'a [u8],
    format: u16,
    count: usize,
}

impl<'a> Coverage<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let format = read_u16(data, 0)?;
        let count = usize::from(read_u16(data, 2)?);
        match format {
            1 if data.len() >= 4 + count * 2 => Some(Self {
                data,
                format,
                count,
            }),
            2 if data.len() >= 4 + count * 6 => Some(Self {
                data,
                format,
                count,
            }),
            _ => None,
        }
    }

    /// Return the coverage index of `gid` using O(log N) binary search, or `None` if uncovered.
    #[inline]
    pub fn get(&self, gid: u16) -> Option<u16> {
        match self.format {
            1 => {
                let mut lo = 0usize;
                let mut hi = self.count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let g = read_u16(self.data, 4 + mid * 2)?;
                    if gid < g {
                        hi = mid;
                    } else if gid > g {
                        lo = mid + 1;
                    } else {
                        return Some(mid as u16);
                    }
                }
                None
            }
            2 => {
                let mut lo = 0usize;
                let mut hi = self.count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let rec = 4 + mid * 6;
                    let start = read_u16(self.data, rec)?;
                    let end = read_u16(self.data, rec + 2)?;
                    if gid < start {
                        hi = mid;
                    } else if gid > end {
                        lo = mid + 1;
                    } else {
                        let start_idx = read_u16(self.data, rec + 4)?;
                        return start_idx.checked_add(gid - start);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Returns true if any GID in `gids` is covered by this Coverage table.
    pub fn intersects_any(&self, gids: &[u16]) -> bool {
        gids.iter().any(|&g| g != 0 && self.get(g).is_some())
    }
}

/// Zero-copy OpenType `ClassDef` table (Format 1 contiguous array & Format 2 sorted ranges).
#[derive(Debug, Clone, Copy)]
pub struct ClassDef<'a> {
    data: &'a [u8],
    format: u16,
}

impl<'a> ClassDef<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let format = read_u16(data, 0)?;
        match format {
            1 if data.len() >= 6 => Some(Self { data, format }),
            2 if data.len() >= 4 => Some(Self { data, format }),
            _ => None,
        }
    }

    /// Return the OpenType class value for `gid` (`0` if unassigned).
    #[inline]
    pub fn get(&self, gid: u16) -> u16 {
        match self.format {
            1 => {
                let Some(start_gid) = read_u16(self.data, 2) else {
                    return 0;
                };
                let Some(glyph_count) = read_u16(self.data, 4) else {
                    return 0;
                };
                if gid < start_gid {
                    return 0;
                }
                let idx = usize::from(gid - start_gid);
                if idx >= usize::from(glyph_count) {
                    return 0;
                }
                read_u16(self.data, 6 + idx * 2).unwrap_or(0)
            }
            2 => {
                let Some(range_count) = read_u16(self.data, 2).map(usize::from) else {
                    return 0;
                };
                if 4 + range_count * 6 > self.data.len() {
                    return 0;
                }
                let mut lo = 0usize;
                let mut hi = range_count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let rec = 4 + mid * 6;
                    let Some(start) = read_u16(self.data, rec) else {
                        return 0;
                    };
                    let Some(end) = read_u16(self.data, rec + 2) else {
                        return 0;
                    };
                    if gid < start {
                        hi = mid;
                    } else if gid > end {
                        lo = mid + 1;
                    } else {
                        return read_u16(self.data, rec + 4).unwrap_or(0);
                    }
                }
                0
            }
            _ => 0,
        }
    }
}

/// Shared OpenType Layout `ScriptList` / `FeatureList` / `LookupList` resolver used by `GSUB` and `GPOS`.
pub fn collect_feature_lookups(
    table: &[u8],
    script_list_off: usize,
    feature_list_off: usize,
    preferred_scripts: &[[u8; 4]],
    preferred_lang: Option<[u8; 4]>,
    enabled_features: &[[u8; 4]],
) -> Vec<u16> {
    let mut lookups = Vec::new();
    let Some(script_list) = table.get(script_list_off..) else {
        return lookups;
    };
    let Some(feature_list) = table.get(feature_list_off..) else {
        return lookups;
    };

    let Some(lang_sys) = resolve_lang_sys(script_list, preferred_scripts, preferred_lang) else {
        return lookups;
    };
    if lang_sys.len() < 6 {
        return lookups;
    }

    let req_feature = read_u16(lang_sys, 2).unwrap_or(0xFFFF);
    let feature_index_count = usize::from(read_u16(lang_sys, 4).unwrap_or(0));

    let total_features = usize::from(read_u16(feature_list, 0).unwrap_or(0));
    let mut selected_features: Vec<u16> = Vec::new();
    if req_feature != 0xFFFF && usize::from(req_feature) < total_features {
        selected_features.push(req_feature);
    }

    for i in 0..feature_index_count {
        let Some(f_idx) = read_u16(lang_sys, 6 + i * 2) else {
            break;
        };
        if usize::from(f_idx) >= total_features {
            continue;
        }
        let rec = 2 + usize::from(f_idx) * 6;
        let Some(tag_bytes) = feature_list.get(rec..rec + 4) else {
            continue;
        };
        let tag = [tag_bytes[0], tag_bytes[1], tag_bytes[2], tag_bytes[3]];
        if enabled_features.contains(&tag) {
            selected_features.push(f_idx);
        }
    }

    for f_idx in selected_features {
        let rec = 2 + usize::from(f_idx) * 6;
        let Some(f_off) = read_u16(feature_list, rec + 4).map(usize::from) else {
            continue;
        };
        let Some(feat) = feature_list.get(f_off..) else {
            continue;
        };
        let Some(lookup_count) = read_u16(feat, 2).map(usize::from) else {
            continue;
        };
        for j in 0..lookup_count {
            if let Some(l_idx) = read_u16(feat, 4 + j * 2) {
                lookups.push(l_idx);
            }
        }
    }

    lookups.sort_unstable();
    lookups.dedup();
    lookups
}

fn resolve_lang_sys<'a>(
    script_list: &'a [u8],
    preferred_scripts: &[[u8; 4]],
    preferred_lang: Option<[u8; 4]>,
) -> Option<&'a [u8]> {
    let script_count = usize::from(read_u16(script_list, 0)?);
    let mut chosen_script_off: Option<usize> = None;

    'outer: for &want in preferred_scripts {
        for i in 0..script_count {
            let rec = 2 + i * 6;
            let Some(tag) = script_list.get(rec..rec + 4) else {
                break;
            };
            if tag == want {
                chosen_script_off = read_u16(script_list, rec + 4).map(usize::from);
                break 'outer;
            }
        }
    }
    // Fallback to DFLT or first available script
    if chosen_script_off.is_none() {
        for i in 0..script_count {
            let rec = 2 + i * 6;
            let Some(tag) = script_list.get(rec..rec + 4) else {
                break;
            };
            if tag == b"DFLT" {
                chosen_script_off = read_u16(script_list, rec + 4).map(usize::from);
                break;
            }
        }
    }
    if chosen_script_off.is_none() && script_count > 0 {
        chosen_script_off = read_u16(script_list, 6).map(usize::from);
    }

    let script = script_list.get(chosen_script_off?..)?;
    if script.len() < 4 {
        return None;
    }
    let default_lang_off = usize::from(read_u16(script, 0)?);
    let lang_count = usize::from(read_u16(script, 2)?);

    if let Some(want_lang) = preferred_lang {
        for i in 0..lang_count {
            let rec = 4 + i * 6;
            let Some(tag) = script.get(rec..rec + 4) else {
                break;
            };
            if tag == want_lang {
                let off = usize::from(read_u16(script, rec + 4)?);
                if off != 0 && off < script.len() {
                    return script.get(off..);
                }
            }
        }
    }

    if default_lang_off != 0 && default_lang_off < script.len() {
        return script.get(default_lang_off..);
    }
    if lang_count > 0 {
        let off = usize::from(read_u16(script, 8)?);
        if off != 0 && off < script.len() {
            return script.get(off..);
        }
    }
    None
}

#[inline]
pub(crate) fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let s = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
pub(crate) fn read_i16(buf: &[u8], off: usize) -> Option<i16> {
    let s = buf.get(off..off.checked_add(2)?)?;
    Some(i16::from_be_bytes([s[0], s[1]]))
}

#[inline]
pub(crate) fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
