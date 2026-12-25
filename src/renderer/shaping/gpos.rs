//! OpenType `GPOS` (Glyph Positioning) engine supporting LookupTypes 1–9:
//! 1: SinglePos, 2: PairPos (Format 1 explicit pairs & Format 2 class-based kerning),
//! 3: Cursive, 4: MarkToBase, 5: MarkToLigature, 6: MarkToMark,
//! 7: ContextPos, 8: ChainingContextPos, 9: ExtensionPos.

use super::buffer::GLYPH_FLAG_IS_MARK;
use super::gdef::{
    ClassDef, Coverage, GdefTable, GlyphClass, LOOKUP_FLAG_USE_MARK_FILTERING_SET,
    collect_feature_lookups, read_i16, read_u16, read_u32,
};
use super::gsub::{
    WorkGlyph, match_backtrack_classes, match_backtrack_coverages, match_backtrack_gids,
    match_forward_classes, match_forward_coverages, match_forward_gids, match_lookahead_classes,
    match_lookahead_coverages, match_lookahead_gids,
};

const MAX_RECURSION_DEPTH: usize = 16;

/// Parsed OpenType `ValueRecord` adjustments in design units.
#[derive(Debug, Clone, Copy, Default)]
struct ValueRecord {
    x_placement: i16,
    y_placement: i16,
    x_advance: i16,
    y_advance: i16,
}

impl ValueRecord {
    /// Byte size of a `ValueRecord` for a given `valueFormat` bitmask (bits 0..8).
    #[inline]
    fn byte_size(format: u16) -> usize {
        // Each of the 8 low bits adds a 2-byte field (4 metrics + 4 device table offsets).
        ((format & 0x00FF).count_ones() as usize) * 2
    }

    fn parse(buf: &[u8], off: usize, format: u16) -> Option<Self> {
        let mut pos = off;
        let mut rec = Self::default();
        if (format & 0x0001) != 0 {
            rec.x_placement = read_i16(buf, pos)?;
            pos += 2;
        }
        if (format & 0x0002) != 0 {
            rec.y_placement = read_i16(buf, pos)?;
            pos += 2;
        }
        if (format & 0x0004) != 0 {
            rec.x_advance = read_i16(buf, pos)?;
            pos += 2;
        }
        if (format & 0x0008) != 0 {
            rec.y_advance = read_i16(buf, pos)?;
            pos += 2;
        }
        // Skip optional device/variation offsets safely
        let device_bits = ((format & 0x00F0).count_ones() as usize) * 2;
        if pos + device_bits > buf.len() {
            return None;
        }
        Some(rec)
    }

    #[inline]
    fn apply_to(self, g: &mut WorkGlyph) {
        g.x_offset += i32::from(self.x_placement);
        g.y_offset += i32::from(self.y_placement);
        g.x_advance += i32::from(self.x_advance);
        g.y_advance += i32::from(self.y_advance);
    }

    #[inline]
    fn is_non_zero(self) -> bool {
        self.x_placement != 0 || self.y_placement != 0 || self.x_advance != 0 || self.y_advance != 0
    }
}

/// Parse an OpenType Anchor table (Formats 1, 2, 3) into `(x, y)` design units.
#[inline]
fn parse_anchor(table: &[u8], off: usize) -> Option<(i16, i16)> {
    if off == 0 || off + 6 > table.len() {
        return None;
    }
    let fmt = read_u16(table, off)?;
    if !matches!(fmt, 1..=3) {
        return None;
    }
    let x = read_i16(table, off + 2)?;
    let y = read_i16(table, off + 4)?;
    Some((x, y))
}

/// Zero-copy OpenType `GPOS` table parser & executor.
#[derive(Debug, Clone, Copy)]
pub struct GposTable<'a> {
    data: &'a [u8],
    script_list_off: usize,
    feature_list_off: usize,
    lookup_list_off: usize,
}

impl<'a> GposTable<'a> {
    /// Parse `GPOS` table with strict `majorVersion == 1` guard.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let major = read_u16(data, 0)?;
        if major != 1 {
            return None;
        }
        let script_list_off = usize::from(read_u16(data, 4)?);
        let feature_list_off = usize::from(read_u16(data, 6)?);
        let lookup_list_off = usize::from(read_u16(data, 8)?);
        if script_list_off >= data.len()
            || feature_list_off >= data.len()
            || lookup_list_off >= data.len()
        {
            return None;
        }
        Some(Self {
            data,
            script_list_off,
            feature_list_off,
            lookup_list_off,
        })
    }

    /// Collect sorted deduplicated lookup indices for script/lang/features.
    pub fn collect_lookups(
        &self,
        preferred_scripts: &[[u8; 4]],
        preferred_lang: Option<[u8; 4]>,
        enabled_features: &[[u8; 4]],
    ) -> Vec<u16> {
        collect_feature_lookups(
            self.data,
            self.script_list_off,
            self.feature_list_off,
            preferred_scripts,
            preferred_lang,
            enabled_features,
        )
    }

    /// Returns true if `GPOS` exposes at least one `kern` feature lookup for the script/lang.
    pub fn has_kern_feature(
        &self,
        preferred_scripts: &[[u8; 4]],
        preferred_lang: Option<[u8; 4]>,
    ) -> bool {
        !self
            .collect_lookups(preferred_scripts, preferred_lang, &[*b"kern"])
            .is_empty()
    }

    /// Query direct horizontal pair kerning (`x_advance` delta on first glyph) for `(left, right)`.
    pub fn query_pair_kern(
        &self,
        preferred_scripts: &[[u8; 4]],
        preferred_lang: Option<[u8; 4]>,
        left_gid: u16,
        right_gid: u16,
    ) -> i32 {
        let lookups = self.collect_lookups(preferred_scripts, preferred_lang, &[*b"kern"]);
        let mut total = 0i32;
        for l_idx in lookups {
            let Some((ltype, _flag, _mfs, subs)) = self.get_lookup(l_idx) else {
                continue;
            };
            for sub_off in subs {
                let Some((eff_type, eff_off)) = self.resolve_extension(ltype, sub_off) else {
                    continue;
                };
                if eff_type == 2
                    && let Some((v1, _v2)) = self.lookup_pair_pos(eff_off, left_gid, right_gid)
                {
                    total += i32::from(v1.x_advance);
                    break;
                }
            }
        }
        total
    }

    /// Execute `GPOS` lookups in strict lookup-index order across `glyphs`.
    pub fn apply_lookups(&self, lookups: &[u16], glyphs: &mut [WorkGlyph], gdef: &GdefTable<'_>) {
        for &l_idx in lookups {
            self.apply_lookup(l_idx, glyphs, gdef, 0);
        }
    }

    fn get_lookup(&self, lookup_idx: u16) -> Option<(u16, u16, Option<u16>, Vec<usize>)> {
        let list = self.data.get(self.lookup_list_off..)?;
        let count = read_u16(list, 0)?;
        if lookup_idx >= count {
            return None;
        }
        let rel = usize::from(read_u16(list, 2 + usize::from(lookup_idx) * 2)?);
        let lookup_off = self.lookup_list_off.checked_add(rel)?;
        let lookup = self.data.get(lookup_off..)?;
        if lookup.len() < 6 {
            return None;
        }
        let ltype = read_u16(lookup, 0)?;
        let lflag = read_u16(lookup, 2)?;
        let sub_count = usize::from(read_u16(lookup, 4)?);
        if 6 + sub_count * 2 > lookup.len() {
            return None;
        }
        let mut subs = Vec::with_capacity(sub_count);
        for i in 0..sub_count {
            let s_rel = usize::from(read_u16(lookup, 6 + i * 2)?);
            if let Some(abs) = lookup_off.checked_add(s_rel)
                && abs < self.data.len()
            {
                subs.push(abs);
            }
        }
        let mfs = if (lflag & LOOKUP_FLAG_USE_MARK_FILTERING_SET) != 0 {
            read_u16(lookup, 6 + sub_count * 2)
        } else {
            None
        };
        Some((ltype, lflag, mfs, subs))
    }

    fn resolve_extension(&self, ltype: u16, sub_off: usize) -> Option<(u16, usize)> {
        if ltype != 9 {
            return Some((ltype, sub_off));
        }
        let sub = self.data.get(sub_off..)?;
        if sub.len() < 8 {
            return None;
        }
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let ext_type = read_u16(sub, 2)?;
        if ext_type == 9 {
            return None;
        }
        let ext_rel = read_u32(sub, 4)? as usize;
        let abs = sub_off.checked_add(ext_rel)?;
        if abs >= self.data.len() {
            return None;
        }
        Some((ext_type, abs))
    }

    fn apply_lookup(
        &self,
        lookup_idx: u16,
        glyphs: &mut [WorkGlyph],
        gdef: &GdefTable<'_>,
        depth: usize,
    ) {
        if depth >= MAX_RECURSION_DEPTH || glyphs.is_empty() {
            return;
        }
        let Some((ltype, lflag, mfs, subtables)) = self.get_lookup(lookup_idx) else {
            return;
        };

        let mut idx = 0usize;
        while idx < glyphs.len() {
            if gdef.should_ignore(glyphs[idx].gid, lflag, mfs) {
                idx += 1;
                continue;
            }
            let mut step = 1usize;
            for &sub_off in &subtables {
                let Some((eff_type, eff_off)) = self.resolve_extension(ltype, sub_off) else {
                    continue;
                };
                if let Some(advance) =
                    self.apply_subtable_at(eff_type, eff_off, glyphs, idx, gdef, lflag, mfs, depth)
                {
                    step = advance.max(1);
                    break;
                }
            }
            idx += step;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_subtable_at(
        &self,
        ltype: u16,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
        depth: usize,
    ) -> Option<usize> {
        match ltype {
            1 => self.apply_single_pos(sub_off, glyphs, idx).then_some(1),
            2 => self.apply_pair_pos(sub_off, glyphs, idx, gdef, lflag, mfs),
            3 => self
                .apply_cursive(sub_off, glyphs, idx, gdef, lflag, mfs)
                .then_some(1),
            4 => self
                .apply_mark_to_base(sub_off, glyphs, idx, gdef)
                .then_some(1),
            5 => self
                .apply_mark_to_ligature(sub_off, glyphs, idx, gdef)
                .then_some(1),
            6 => self
                .apply_mark_to_mark(sub_off, glyphs, idx, gdef)
                .then_some(1),
            7 => self.apply_context_pos(sub_off, glyphs, idx, gdef, lflag, mfs, depth),
            8 => self.apply_chaining_context_pos(sub_off, glyphs, idx, gdef, lflag, mfs, depth),
            _ => None,
        }
    }

    /// GPOS LookupType 1: Single Adjustment Positioning (Format 1 & Format 2).
    fn apply_single_pos(&self, sub_off: usize, glyphs: &mut [WorkGlyph], idx: usize) -> bool {
        let Some(sub) = self.data.get(sub_off..) else {
            return false;
        };
        let (Some(fmt), Some(cov_off), Some(val_fmt)) = (
            read_u16(sub, 0),
            read_u16(sub, 2).map(usize::from),
            read_u16(sub, 4),
        ) else {
            return false;
        };
        let Some(cov) = sub.get(cov_off..).and_then(Coverage::parse) else {
            return false;
        };
        let Some(cov_idx) = cov.get(glyphs[idx].gid) else {
            return false;
        };
        match fmt {
            1 => {
                if let Some(vr) = ValueRecord::parse(sub, 6, val_fmt) {
                    vr.apply_to(&mut glyphs[idx]);
                    return true;
                }
                false
            }
            2 => {
                let Some(val_count) = read_u16(sub, 6) else {
                    return false;
                };
                if cov_idx >= val_count {
                    return false;
                }
                let rec_size = ValueRecord::byte_size(val_fmt);
                let rec_off = 8 + usize::from(cov_idx) * rec_size;
                if let Some(vr) = ValueRecord::parse(sub, rec_off, val_fmt) {
                    vr.apply_to(&mut glyphs[idx]);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// GPOS LookupType 2: Pair Adjustment Positioning (Format 1 explicit pairs & Format 2 class matrix).
    fn apply_pair_pos(
        &self,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
    ) -> Option<usize> {
        let mut next = idx + 1;
        while next < glyphs.len() && gdef.should_ignore(glyphs[next].gid, lflag, mfs) {
            next += 1;
        }
        if next >= glyphs.len() {
            return None;
        }
        let (v1, v2) = self.lookup_pair_pos(sub_off, glyphs[idx].gid, glyphs[next].gid)?;
        v1.apply_to(&mut glyphs[idx]);
        v2.apply_to(&mut glyphs[next]);
        // Per OpenType spec: if second glyph has a non-zero ValueRecord, advance past it
        if v2.is_non_zero() {
            Some((next - idx) + 1)
        } else {
            Some(1)
        }
    }

    fn lookup_pair_pos(
        &self,
        sub_off: usize,
        first_gid: u16,
        second_gid: u16,
    ) -> Option<(ValueRecord, ValueRecord)> {
        let sub = self.data.get(sub_off..)?;
        let fmt = read_u16(sub, 0)?;
        let cov_off = usize::from(read_u16(sub, 2)?);
        let cov = Coverage::parse(sub.get(cov_off..)?)?;
        let cov_idx = cov.get(first_gid)?;
        let val_fmt1 = read_u16(sub, 4)?;
        let val_fmt2 = read_u16(sub, 6)?;
        let sz1 = ValueRecord::byte_size(val_fmt1);
        let sz2 = ValueRecord::byte_size(val_fmt2);

        match fmt {
            1 => {
                let set_count = read_u16(sub, 8)?;
                if cov_idx >= set_count {
                    return None;
                }
                let set_off = usize::from(read_u16(sub, 10 + usize::from(cov_idx) * 2)?);
                let pair_set = sub.get(set_off..)?;
                let pair_count = usize::from(read_u16(pair_set, 0)?);
                let rec_size = 2 + sz1 + sz2;
                if 2 + pair_count * rec_size > pair_set.len() {
                    return None;
                }

                // Binary search PairValueRecord array sorted by secondGlyph
                let mut lo = 0usize;
                let mut hi = pair_count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let rec = 2 + mid * rec_size;
                    let g2 = read_u16(pair_set, rec)?;
                    if second_gid < g2 {
                        hi = mid;
                    } else if second_gid > g2 {
                        lo = mid + 1;
                    } else {
                        let v1 = ValueRecord::parse(pair_set, rec + 2, val_fmt1)?;
                        let v2 = ValueRecord::parse(pair_set, rec + 2 + sz1, val_fmt2)?;
                        return Some((v1, v2));
                    }
                }
                None
            }
            2 => {
                let cd1_off = usize::from(read_u16(sub, 8)?);
                let cd2_off = usize::from(read_u16(sub, 10)?);
                let c1_count = usize::from(read_u16(sub, 12)?);
                let c2_count = usize::from(read_u16(sub, 14)?);
                let cd1 = ClassDef::parse(sub.get(cd1_off..)?)?;
                let cd2 = ClassDef::parse(sub.get(cd2_off..)?)?;
                let cls1 = usize::from(cd1.get(first_gid));
                let cls2 = usize::from(cd2.get(second_gid));
                if cls1 >= c1_count || cls2 >= c2_count {
                    return None;
                }
                let rec_size = sz1 + sz2;
                let cell_off = 16 + (cls1 * c2_count + cls2) * rec_size;
                let v1 = ValueRecord::parse(sub, cell_off, val_fmt1)?;
                let v2 = ValueRecord::parse(sub, cell_off + sz1, val_fmt2)?;
                Some((v1, v2))
            }
            _ => None,
        }
    }

    /// GPOS LookupType 3: Cursive Attachment Positioning (entry/exit anchor alignment).
    fn apply_cursive(
        &self,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
    ) -> bool {
        let Some(sub) = self.data.get(sub_off..) else {
            return false;
        };
        if read_u16(sub, 0) != Some(1) {
            return false;
        }
        let Some(cov) = read_u16(sub, 2)
            .and_then(|o| sub.get(usize::from(o)..))
            .and_then(Coverage::parse)
        else {
            return false;
        };
        let Some(entry_count) = read_u16(sub, 4) else {
            return false;
        };
        let Some(idx1) = cov.get(glyphs[idx].gid) else {
            return false;
        };
        if idx1 >= entry_count {
            return false;
        }
        let exit_off = match read_u16(sub, 6 + usize::from(idx1) * 4 + 2) {
            Some(o) if o != 0 => usize::from(o),
            _ => return false,
        };
        let Some((exit_x, exit_y)) = parse_anchor(sub, exit_off) else {
            return false;
        };

        // Find next non-ignored glyph
        let mut next = idx + 1;
        while next < glyphs.len() && gdef.should_ignore(glyphs[next].gid, lflag, mfs) {
            next += 1;
        }
        if next >= glyphs.len() {
            return false;
        }
        let Some(idx2) = cov.get(glyphs[next].gid) else {
            return false;
        };
        if idx2 >= entry_count {
            return false;
        }
        let entry_off = match read_u16(sub, 6 + usize::from(idx2) * 4) {
            Some(o) if o != 0 => usize::from(o),
            _ => return false,
        };
        let Some((entry_x, entry_y)) = parse_anchor(sub, entry_off) else {
            return false;
        };

        // Align next glyph's entry anchor onto current glyph's exit anchor
        let dx = i32::from(exit_x) - i32::from(entry_x);
        let dy = i32::from(exit_y) - i32::from(entry_y);
        glyphs[idx].x_advance = dx.max(0);
        glyphs[next].y_offset += dy;
        true
    }

    /// GPOS LookupType 4: Mark-to-Base Attachment Positioning.
    fn apply_mark_to_base(
        &self,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
    ) -> bool {
        let Some(sub) = self.data.get(sub_off..) else {
            return false;
        };
        if read_u16(sub, 0) != Some(1) {
            return false;
        }
        let Some(mark_cov) = read_u16(sub, 2)
            .and_then(|o| sub.get(usize::from(o)..))
            .and_then(Coverage::parse)
        else {
            return false;
        };
        let Some(mark_idx) = mark_cov.get(glyphs[idx].gid) else {
            return false;
        };
        let Some(base_cov) = read_u16(sub, 4)
            .and_then(|o| sub.get(usize::from(o)..))
            .and_then(Coverage::parse)
        else {
            return false;
        };
        let Some(class_count) = read_u16(sub, 6).map(usize::from) else {
            return false;
        };
        let Some(mark_arr_off) = read_u16(sub, 8).map(usize::from) else {
            return false;
        };
        let Some(base_arr_off) = read_u16(sub, 10).map(usize::from) else {
            return false;
        };

        // Find immediately preceding Base glyph (skipping intervening marks)
        let mut base_pos = idx;
        loop {
            if base_pos == 0 {
                return false;
            }
            base_pos -= 1;
            let cls = gdef.glyph_class(glyphs[base_pos].gid);
            let is_mark =
                cls == GlyphClass::Mark || (glyphs[base_pos].flags & GLYPH_FLAG_IS_MARK) != 0;
            if !is_mark {
                break;
            }
        }

        let Some(base_idx) = base_cov.get(glyphs[base_pos].gid) else {
            return false;
        };

        let Some(mark_arr) = sub.get(mark_arr_off..) else {
            return false;
        };
        let Some((mark_class, mark_anchor)) = lookup_mark_record(mark_arr, mark_idx) else {
            return false;
        };
        if usize::from(mark_class) >= class_count {
            return false;
        }

        let Some(base_arr) = sub.get(base_arr_off..) else {
            return false;
        };
        let Some(base_count) = read_u16(base_arr, 0) else {
            return false;
        };
        if base_idx >= base_count {
            return false;
        }
        let anchor_rec_off =
            2 + (usize::from(base_idx) * class_count + usize::from(mark_class)) * 2;
        let anchor_off = match read_u16(base_arr, anchor_rec_off) {
            Some(o) if o != 0 => usize::from(o),
            _ => return false,
        };
        let Some(base_anchor) = parse_anchor(base_arr, anchor_off) else {
            return false;
        };

        // Compute offset relative to the pen position at `idx`
        let mut advance_x_between = 0i32;
        let mut advance_y_between = 0i32;
        for g in &glyphs[base_pos..idx] {
            advance_x_between += g.x_advance;
            advance_y_between += g.y_advance;
        }
        glyphs[idx].x_offset = glyphs[base_pos].x_offset + i32::from(base_anchor.0)
            - i32::from(mark_anchor.0)
            - advance_x_between;
        glyphs[idx].y_offset = glyphs[base_pos].y_offset + i32::from(base_anchor.1)
            - i32::from(mark_anchor.1)
            - advance_y_between;
        glyphs[idx].flags |= GLYPH_FLAG_IS_MARK;
        true
    }

    /// GPOS LookupType 5: Mark-to-Ligature Attachment Positioning.
    fn apply_mark_to_ligature(
        &self,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
    ) -> bool {
        let Some(sub) = self.data.get(sub_off..) else {
            return false;
        };
        if read_u16(sub, 0) != Some(1) {
            return false;
        }
        let Some(mark_cov) = read_u16(sub, 2)
            .and_then(|o| sub.get(usize::from(o)..))
            .and_then(Coverage::parse)
        else {
            return false;
        };
        let Some(mark_idx) = mark_cov.get(glyphs[idx].gid) else {
            return false;
        };
        let Some(lig_cov) = read_u16(sub, 4)
            .and_then(|o| sub.get(usize::from(o)..))
            .and_then(Coverage::parse)
        else {
            return false;
        };
        let Some(class_count) = read_u16(sub, 6).map(usize::from) else {
            return false;
        };
        let Some(mark_arr_off) = read_u16(sub, 8).map(usize::from) else {
            return false;
        };
        let Some(lig_arr_off) = read_u16(sub, 10).map(usize::from) else {
            return false;
        };

        // Locate preceding Ligature glyph
        let mut lig_pos = idx;
        loop {
            if lig_pos == 0 {
                return false;
            }
            lig_pos -= 1;
            let cls = gdef.glyph_class(glyphs[lig_pos].gid);
            let is_mark =
                cls == GlyphClass::Mark || (glyphs[lig_pos].flags & GLYPH_FLAG_IS_MARK) != 0;
            if !is_mark {
                break;
            }
        }
        let Some(lig_idx) = lig_cov.get(glyphs[lig_pos].gid) else {
            return false;
        };

        let Some(mark_arr) = sub.get(mark_arr_off..) else {
            return false;
        };
        let Some((mark_class, mark_anchor)) = lookup_mark_record(mark_arr, mark_idx) else {
            return false;
        };
        if usize::from(mark_class) >= class_count {
            return false;
        }

        let Some(lig_arr) = sub.get(lig_arr_off..) else {
            return false;
        };
        let Some(lig_count) = read_u16(lig_arr, 0) else {
            return false;
        };
        if lig_idx >= lig_count {
            return false;
        }
        let Some(attach_off) = read_u16(lig_arr, 2 + usize::from(lig_idx) * 2).map(usize::from)
        else {
            return false;
        };
        let Some(lig_attach) = lig_arr.get(attach_off..) else {
            return false;
        };
        let Some(comp_count) = read_u16(lig_attach, 0).map(usize::from) else {
            return false;
        };
        if comp_count == 0 {
            return false;
        }

        // Choose component index matching lig_id if tracked, else last component
        let comp_idx = if glyphs[idx].lig_id != 0 && glyphs[idx].lig_id == glyphs[lig_pos].lig_id {
            usize::from(glyphs[idx].lig_comp).min(comp_count - 1)
        } else {
            comp_count - 1
        };

        let anchor_rec_off = 2 + (comp_idx * class_count + usize::from(mark_class)) * 2;
        let anchor_off = match read_u16(lig_attach, anchor_rec_off) {
            Some(o) if o != 0 => usize::from(o),
            _ => return false,
        };
        let Some(lig_anchor) = parse_anchor(lig_attach, anchor_off) else {
            return false;
        };

        let mut advance_x_between = 0i32;
        let mut advance_y_between = 0i32;
        for g in &glyphs[lig_pos..idx] {
            advance_x_between += g.x_advance;
            advance_y_between += g.y_advance;
        }
        glyphs[idx].x_offset = glyphs[lig_pos].x_offset + i32::from(lig_anchor.0)
            - i32::from(mark_anchor.0)
            - advance_x_between;
        glyphs[idx].y_offset = glyphs[lig_pos].y_offset + i32::from(lig_anchor.1)
            - i32::from(mark_anchor.1)
            - advance_y_between;
        glyphs[idx].flags |= GLYPH_FLAG_IS_MARK;
        true
    }

    /// GPOS LookupType 6: Mark-to-Mark Attachment Positioning.
    fn apply_mark_to_mark(
        &self,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
    ) -> bool {
        if idx == 0 {
            return false;
        }
        let Some(sub) = self.data.get(sub_off..) else {
            return false;
        };
        if read_u16(sub, 0) != Some(1) {
            return false;
        }
        let Some(mark1_cov) = read_u16(sub, 2)
            .and_then(|o| sub.get(usize::from(o)..))
            .and_then(Coverage::parse)
        else {
            return false;
        };
        let Some(mark1_idx) = mark1_cov.get(glyphs[idx].gid) else {
            return false;
        };
        let Some(mark2_cov) = read_u16(sub, 4)
            .and_then(|o| sub.get(usize::from(o)..))
            .and_then(Coverage::parse)
        else {
            return false;
        };
        let Some(class_count) = read_u16(sub, 6).map(usize::from) else {
            return false;
        };
        let Some(mark1_arr_off) = read_u16(sub, 8).map(usize::from) else {
            return false;
        };
        let Some(mark2_arr_off) = read_u16(sub, 10).map(usize::from) else {
            return false;
        };

        let prev_pos = idx - 1;
        let prev_is_mark = gdef.glyph_class(glyphs[prev_pos].gid) == GlyphClass::Mark
            || (glyphs[prev_pos].flags & GLYPH_FLAG_IS_MARK) != 0;
        if !prev_is_mark {
            return false;
        }
        let Some(mark2_idx) = mark2_cov.get(glyphs[prev_pos].gid) else {
            return false;
        };

        let Some(mark1_arr) = sub.get(mark1_arr_off..) else {
            return false;
        };
        let Some((mark1_class, mark1_anchor)) = lookup_mark_record(mark1_arr, mark1_idx) else {
            return false;
        };
        if usize::from(mark1_class) >= class_count {
            return false;
        }

        let Some(mark2_arr) = sub.get(mark2_arr_off..) else {
            return false;
        };
        let Some(mark2_count) = read_u16(mark2_arr, 0) else {
            return false;
        };
        if mark2_idx >= mark2_count {
            return false;
        }
        let anchor_rec_off =
            2 + (usize::from(mark2_idx) * class_count + usize::from(mark1_class)) * 2;
        let anchor_off = match read_u16(mark2_arr, anchor_rec_off) {
            Some(o) if o != 0 => usize::from(o),
            _ => return false,
        };
        let Some(mark2_anchor) = parse_anchor(mark2_arr, anchor_off) else {
            return false;
        };

        glyphs[idx].x_offset = glyphs[prev_pos].x_offset + i32::from(mark2_anchor.0)
            - i32::from(mark1_anchor.0)
            - glyphs[prev_pos].x_advance;
        glyphs[idx].y_offset = glyphs[prev_pos].y_offset + i32::from(mark2_anchor.1)
            - i32::from(mark1_anchor.1)
            - glyphs[prev_pos].y_advance;
        glyphs[idx].flags |= GLYPH_FLAG_IS_MARK;
        true
    }

    /// GPOS LookupType 7: Contextual Positioning (Formats 1, 2, 3).
    #[allow(clippy::too_many_arguments)]
    fn apply_context_pos(
        &self,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
        depth: usize,
    ) -> Option<usize> {
        let sub = self.data.get(sub_off..)?;
        let fmt = read_u16(sub, 0)?;

        match fmt {
            1 => {
                let cov = Coverage::parse(sub.get(usize::from(read_u16(sub, 2)?)..)?)?;
                let cov_idx = cov.get(glyphs[idx].gid)?;
                if cov_idx >= read_u16(sub, 4)? {
                    return None;
                }
                let rule_set =
                    sub.get(usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?)..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let rule = rule_set.get(usize::from(read_u16(rule_set, 2 + r * 2)?)..)?;
                    let g_count = usize::from(read_u16(rule, 0)?);
                    let seq_count = usize::from(read_u16(rule, 2)?);
                    if g_count == 0 {
                        continue;
                    }
                    if let Some(positions) =
                        match_forward_gids(glyphs, idx, g_count - 1, &rule[4..], gdef, lflag, mfs)
                    {
                        let rec_off = 4 + (g_count - 1) * 2;
                        return self.apply_pos_seq_records(
                            rule,
                            rec_off,
                            seq_count,
                            &positions,
                            glyphs,
                            gdef,
                            depth + 1,
                        );
                    }
                }
                None
            }
            2 => {
                let cov = Coverage::parse(sub.get(usize::from(read_u16(sub, 2)?)..)?)?;
                cov.get(glyphs[idx].gid)?;
                let cd = ClassDef::parse(sub.get(usize::from(read_u16(sub, 4)?)..)?)?;
                let cls = cd.get(glyphs[idx].gid);
                if cls >= read_u16(sub, 6)? {
                    return None;
                }
                let set_off = usize::from(read_u16(sub, 8 + usize::from(cls) * 2)?);
                if set_off == 0 {
                    return None;
                }
                let rule_set = sub.get(set_off..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let rule = rule_set.get(usize::from(read_u16(rule_set, 2 + r * 2)?)..)?;
                    let g_count = usize::from(read_u16(rule, 0)?);
                    let seq_count = usize::from(read_u16(rule, 2)?);
                    if g_count == 0 {
                        continue;
                    }
                    if let Some(positions) = match_forward_classes(
                        glyphs,
                        idx,
                        g_count - 1,
                        &rule[4..],
                        &cd,
                        gdef,
                        lflag,
                        mfs,
                    ) {
                        let rec_off = 4 + (g_count - 1) * 2;
                        return self.apply_pos_seq_records(
                            rule,
                            rec_off,
                            seq_count,
                            &positions,
                            glyphs,
                            gdef,
                            depth + 1,
                        );
                    }
                }
                None
            }
            3 => {
                let g_count = usize::from(read_u16(sub, 2)?);
                let seq_count = usize::from(read_u16(sub, 4)?);
                if g_count == 0 {
                    return None;
                }
                let positions =
                    match_forward_coverages(glyphs, idx, g_count, sub, 6, gdef, lflag, mfs)?;
                let rec_off = 6 + g_count * 2;
                self.apply_pos_seq_records(
                    sub,
                    rec_off,
                    seq_count,
                    &positions,
                    glyphs,
                    gdef,
                    depth + 1,
                )
            }
            _ => None,
        }
    }

    /// GPOS LookupType 8: Chaining Contextual Positioning (Formats 1, 2, 3).
    #[allow(clippy::too_many_arguments)]
    fn apply_chaining_context_pos(
        &self,
        sub_off: usize,
        glyphs: &mut [WorkGlyph],
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
        depth: usize,
    ) -> Option<usize> {
        let sub = self.data.get(sub_off..)?;
        let fmt = read_u16(sub, 0)?;

        match fmt {
            1 => {
                let cov = Coverage::parse(sub.get(usize::from(read_u16(sub, 2)?)..)?)?;
                let cov_idx = cov.get(glyphs[idx].gid)?;
                if cov_idx >= read_u16(sub, 4)? {
                    return None;
                }
                let rule_set =
                    sub.get(usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?)..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let rule = rule_set.get(usize::from(read_u16(rule_set, 2 + r * 2)?)..)?;
                    let bt_count = usize::from(read_u16(rule, 0)?);
                    let in_off = 2 + bt_count * 2;
                    let in_count = usize::from(read_u16(rule, in_off)?);
                    if in_count == 0 {
                        continue;
                    }
                    let la_off = in_off + 2 + (in_count - 1) * 2;
                    let la_count = usize::from(read_u16(rule, la_off)?);
                    let seq_off = la_off + 2 + la_count * 2;
                    let seq_count = usize::from(read_u16(rule, seq_off)?);

                    if !match_backtrack_gids(glyphs, idx, bt_count, &rule[2..], gdef, lflag, mfs) {
                        continue;
                    }
                    let Some(positions) = match_forward_gids(
                        glyphs,
                        idx,
                        in_count - 1,
                        &rule[in_off + 2..],
                        gdef,
                        lflag,
                        mfs,
                    ) else {
                        continue;
                    };
                    let last_in = *positions.last()?;
                    if !match_lookahead_gids(
                        glyphs,
                        last_in,
                        la_count,
                        &rule[la_off + 2..],
                        gdef,
                        lflag,
                        mfs,
                    ) {
                        continue;
                    }
                    return self.apply_pos_seq_records(
                        rule,
                        seq_off + 2,
                        seq_count,
                        &positions,
                        glyphs,
                        gdef,
                        depth + 1,
                    );
                }
                None
            }
            2 => {
                let cov = Coverage::parse(sub.get(usize::from(read_u16(sub, 2)?)..)?)?;
                cov.get(glyphs[idx].gid)?;
                let bt_cd = ClassDef::parse(sub.get(usize::from(read_u16(sub, 4)?)..)?)?;
                let in_cd = ClassDef::parse(sub.get(usize::from(read_u16(sub, 6)?)..)?)?;
                let la_cd = ClassDef::parse(sub.get(usize::from(read_u16(sub, 8)?)..)?)?;
                let cls = in_cd.get(glyphs[idx].gid);
                if cls >= read_u16(sub, 10)? {
                    return None;
                }
                let set_off = usize::from(read_u16(sub, 12 + usize::from(cls) * 2)?);
                if set_off == 0 {
                    return None;
                }
                let rule_set = sub.get(set_off..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let rule = rule_set.get(usize::from(read_u16(rule_set, 2 + r * 2)?)..)?;
                    let bt_count = usize::from(read_u16(rule, 0)?);
                    let in_off = 2 + bt_count * 2;
                    let in_count = usize::from(read_u16(rule, in_off)?);
                    if in_count == 0 {
                        continue;
                    }
                    let la_off = in_off + 2 + (in_count - 1) * 2;
                    let la_count = usize::from(read_u16(rule, la_off)?);
                    let seq_off = la_off + 2 + la_count * 2;
                    let seq_count = usize::from(read_u16(rule, seq_off)?);

                    if !match_backtrack_classes(
                        glyphs,
                        idx,
                        bt_count,
                        &rule[2..],
                        &bt_cd,
                        gdef,
                        lflag,
                        mfs,
                    ) {
                        continue;
                    }
                    let Some(positions) = match_forward_classes(
                        glyphs,
                        idx,
                        in_count - 1,
                        &rule[in_off + 2..],
                        &in_cd,
                        gdef,
                        lflag,
                        mfs,
                    ) else {
                        continue;
                    };
                    let last_in = *positions.last()?;
                    if !match_lookahead_classes(
                        glyphs,
                        last_in,
                        la_count,
                        &rule[la_off + 2..],
                        &la_cd,
                        gdef,
                        lflag,
                        mfs,
                    ) {
                        continue;
                    }
                    return self.apply_pos_seq_records(
                        rule,
                        seq_off + 2,
                        seq_count,
                        &positions,
                        glyphs,
                        gdef,
                        depth + 1,
                    );
                }
                None
            }
            3 => {
                let bt_count = usize::from(read_u16(sub, 2)?);
                let in_off = 4 + bt_count * 2;
                let in_count = usize::from(read_u16(sub, in_off)?);
                if in_count == 0 {
                    return None;
                }
                let la_off = in_off + 2 + in_count * 2;
                let la_count = usize::from(read_u16(sub, la_off)?);
                let seq_off = la_off + 2 + la_count * 2;
                let seq_count = usize::from(read_u16(sub, seq_off)?);

                if !match_backtrack_coverages(glyphs, idx, bt_count, sub, 4, gdef, lflag, mfs) {
                    return None;
                }
                let positions = match_forward_coverages(
                    glyphs,
                    idx,
                    in_count,
                    sub,
                    in_off + 2,
                    gdef,
                    lflag,
                    mfs,
                )?;
                let last_in = *positions.last()?;
                if !match_lookahead_coverages(
                    glyphs,
                    last_in,
                    la_count,
                    sub,
                    la_off + 2,
                    gdef,
                    lflag,
                    mfs,
                ) {
                    return None;
                }
                self.apply_pos_seq_records(
                    sub,
                    seq_off + 2,
                    seq_count,
                    &positions,
                    glyphs,
                    gdef,
                    depth + 1,
                )
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_pos_seq_records(
        &self,
        container: &[u8],
        records_off: usize,
        seq_count: usize,
        positions: &[usize],
        glyphs: &mut [WorkGlyph],
        gdef: &GdefTable<'_>,
        depth: usize,
    ) -> Option<usize> {
        if depth >= MAX_RECURSION_DEPTH {
            return None;
        }
        for s in 0..seq_count {
            let rec = records_off + s * 4;
            let seq_idx = usize::from(read_u16(container, rec)?);
            let nested_lookup_idx = read_u16(container, rec + 2)?;
            let Some(&pos) = positions.get(seq_idx) else {
                continue;
            };
            if let Some((nltype, nlflag, nmfs, nsubs)) = self.get_lookup(nested_lookup_idx) {
                for &nsub_off in &nsubs {
                    if let Some((et, eo)) = self.resolve_extension(nltype, nsub_off)
                        && self
                            .apply_subtable_at(et, eo, glyphs, pos, gdef, nlflag, nmfs, depth)
                            .is_some()
                    {
                        break;
                    }
                }
            }
        }
        Some(positions.len().max(1))
    }
}

/// Extract `(mark_class, (anchor_x, anchor_y))` from a MarkArray table for `mark_idx`.
fn lookup_mark_record(mark_arr: &[u8], mark_idx: u16) -> Option<(u16, (i16, i16))> {
    let count = read_u16(mark_arr, 0)?;
    if mark_idx >= count {
        return None;
    }
    let rec = 2 + usize::from(mark_idx) * 4;
    let mark_class = read_u16(mark_arr, rec)?;
    let anchor_off = usize::from(read_u16(mark_arr, rec + 2)?);
    let anchor = parse_anchor(mark_arr, anchor_off)?;
    Some((mark_class, anchor))
}
