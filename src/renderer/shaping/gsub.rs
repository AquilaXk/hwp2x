//! OpenType `GSUB` (Glyph Substitution) engine supporting LookupTypes 1–8:
//! 1: Single, 2: Multiple, 3: Alternate, 4: Ligature, 5: Context,
//! 6: Chaining Context, 7: Extension, 8: Reverse Chaining Contextual Single.
//!
//! Includes strict `majorVersion != 1` (e.g. broken legacy v0 Korean font) guard,
//! output buffer expansion cap `max(4 * input_len, input_len + 64)`, and recursion depth cap `16`.

use super::buffer::{GLYPH_FLAG_IS_LIGATURE, GLYPH_FLAG_IS_MARK, GLYPH_FLAG_UNSAFE_TO_BREAK};
use super::gdef::{
    ClassDef, Coverage, GdefTable, GlyphClass, LOOKUP_FLAG_USE_MARK_FILTERING_SET,
    collect_feature_lookups, read_i16, read_u16, read_u32,
};

/// Maximum nested contextual lookup recursion depth.
const MAX_RECURSION_DEPTH: usize = 16;

/// Working glyph item during `GSUB`/`GPOS` execution.
#[derive(Debug, Clone, Copy)]
pub struct WorkGlyph {
    pub gid: u16,
    pub cluster: u32,
    pub x_advance: i32,
    pub y_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
    pub flags: u16,
    /// Optional per-glyph feature mask (e.g. `ljmo` / `vjmo` / `tjmo` / `isol` / `init` / `medi` / `fina`).
    /// When `0`, global feature activation applies.
    pub feature_mask: u32,
    /// Ligature identifier for `GPOS` Mark-to-Ligature component matching.
    pub lig_id: u16,
    /// Component index within ligature (`0` for non-ligatures).
    pub lig_comp: u8,
}

impl WorkGlyph {
    #[inline]
    pub fn new(gid: u16, cluster: u32, flags: u16) -> Self {
        Self {
            gid,
            cluster,
            x_advance: 0,
            y_advance: 0,
            x_offset: 0,
            y_offset: 0,
            flags,
            feature_mask: 0,
            lig_id: 0,
            lig_comp: 0,
        }
    }
}

/// Zero-copy OpenType `GSUB` table parser & executor.
#[derive(Debug, Clone, Copy)]
pub struct GsubTable<'a> {
    data: &'a [u8],
    script_list_off: usize,
    feature_list_off: usize,
    lookup_list_off: usize,
}

impl<'a> GsubTable<'a> {
    /// Parse `GSUB` table with strict `majorVersion == 1` guard (cleanly returns `None` for v0/malformed).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let _minor = read_u16(data, 2)?;
        if major != 1 {
            // Malformed/legacy GSUB v0 guard: cleanly treat GSUB as absent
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

    /// Collect sorted deduplicated lookup indices for the requested script, language, and features.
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

    /// Check whether any lookup under the specified features covers any GID in `probe_gids`.
    pub fn features_touch_any(
        &self,
        preferred_scripts: &[[u8; 4]],
        preferred_lang: Option<[u8; 4]>,
        features: &[[u8; 4]],
        probe_gids: &[u16],
    ) -> bool {
        let lookups = self.collect_lookups(preferred_scripts, preferred_lang, features);
        for l_idx in lookups {
            if self.lookup_covers_any(l_idx, probe_gids) {
                return true;
            }
        }
        false
    }

    fn lookup_covers_any(&self, lookup_idx: u16, probe_gids: &[u16]) -> bool {
        let Some((ltype, _flag, _mfs, subtables)) = self.get_lookup(lookup_idx) else {
            return false;
        };
        for sub_off in subtables {
            let Some((eff_type, eff_off)) = self.resolve_extension(ltype, sub_off) else {
                continue;
            };
            let Some(sub) = self.data.get(eff_off..) else {
                continue;
            };
            let cov_off_opt = match eff_type {
                1..=4 | 8 => read_u16(sub, 2).map(usize::from),
                5 | 6 => {
                    let fmt = read_u16(sub, 0).unwrap_or(0);
                    if fmt == 1 || fmt == 2 {
                        read_u16(sub, 2).map(usize::from)
                    } else if fmt == 3 {
                        // Format 3: check first input coverage
                        if eff_type == 5 {
                            read_u16(sub, 6).map(usize::from)
                        } else {
                            let bt = usize::from(read_u16(sub, 2).unwrap_or(0));
                            read_u16(sub, 4 + bt * 2 + 2).map(usize::from)
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(cov_rel) = cov_off_opt
                && let Some(cov_slice) = sub.get(cov_rel..)
                && let Some(cov) = Coverage::parse(cov_slice)
                && cov.intersects_any(probe_gids)
            {
                return true;
            }
        }
        false
    }

    /// Execute a list of lookup indices in order across `glyphs`, optionally gating on `required_mask`.
    pub fn apply_lookups(
        &self,
        lookups: &[u16],
        glyphs: &mut Vec<WorkGlyph>,
        gdef: &GdefTable<'_>,
        required_mask: u32,
    ) {
        let max_len = (glyphs.len().saturating_mul(4)).max(glyphs.len().saturating_add(64));
        let mut next_lig_id = 1u16;
        for &l_idx in lookups {
            self.apply_lookup(
                l_idx,
                glyphs,
                gdef,
                required_mask,
                max_len,
                &mut next_lig_id,
                0,
            );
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
        if ltype != 7 {
            return Some((ltype, sub_off));
        }
        let sub = self.data.get(sub_off..)?;
        if sub.len() < 8 {
            return None;
        }
        let format = read_u16(sub, 0)?;
        if format != 1 {
            return None;
        }
        let ext_type = read_u16(sub, 2)?;
        if ext_type == 7 {
            return None; // prevent self-referential extension loop
        }
        let ext_rel = read_u32(sub, 4)? as usize;
        let abs = sub_off.checked_add(ext_rel)?;
        if abs >= self.data.len() {
            return None;
        }
        Some((ext_type, abs))
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_lookup(
        &self,
        lookup_idx: u16,
        glyphs: &mut Vec<WorkGlyph>,
        gdef: &GdefTable<'_>,
        required_mask: u32,
        max_len: usize,
        next_lig_id: &mut u16,
        depth: usize,
    ) {
        if depth >= MAX_RECURSION_DEPTH || glyphs.is_empty() {
            return;
        }
        let Some((ltype, lflag, mfs, subtables)) = self.get_lookup(lookup_idx) else {
            return;
        };

        // LookupType 8 (Reverse Chaining Contextual Single) runs right-to-left
        let is_reverse = ltype == 8
            || (ltype == 7
                && subtables
                    .first()
                    .and_then(|&o| self.resolve_extension(ltype, o))
                    .is_some_and(|(t, _)| t == 8));

        if is_reverse {
            let mut idx = glyphs.len();
            while idx > 0 {
                idx -= 1;
                if gdef.should_ignore(glyphs[idx].gid, lflag, mfs) {
                    continue;
                }
                if required_mask != 0 && (glyphs[idx].feature_mask & required_mask) == 0 {
                    continue;
                }
                for &sub_off in &subtables {
                    if let Some((8, eff_off)) = self.resolve_extension(ltype, sub_off)
                        && self
                            .apply_reverse_chaining_single(eff_off, glyphs, idx, gdef, lflag, mfs)
                    {
                        break;
                    }
                }
            }
            return;
        }

        let mut idx = 0usize;
        while idx < glyphs.len() {
            if gdef.should_ignore(glyphs[idx].gid, lflag, mfs) {
                idx += 1;
                continue;
            }
            if required_mask != 0 && (glyphs[idx].feature_mask & required_mask) == 0 {
                idx += 1;
                continue;
            }

            let mut step = 1usize;
            for &sub_off in &subtables {
                let Some((eff_type, eff_off)) = self.resolve_extension(ltype, sub_off) else {
                    continue;
                };
                if let Some(advance) = self.apply_subtable_at(
                    eff_type,
                    eff_off,
                    glyphs,
                    idx,
                    gdef,
                    lflag,
                    mfs,
                    max_len,
                    next_lig_id,
                    depth,
                ) {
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
        glyphs: &mut Vec<WorkGlyph>,
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
        max_len: usize,
        next_lig_id: &mut u16,
        depth: usize,
    ) -> Option<usize> {
        match ltype {
            1 => self.apply_single(sub_off, glyphs, idx).then_some(1),
            2 => self.apply_multiple(sub_off, glyphs, idx, max_len),
            3 => self.apply_alternate(sub_off, glyphs, idx).then_some(1),
            4 => self.apply_ligature(sub_off, glyphs, idx, gdef, lflag, mfs, next_lig_id),
            5 => self.apply_context(
                sub_off,
                glyphs,
                idx,
                gdef,
                lflag,
                mfs,
                max_len,
                next_lig_id,
                depth,
            ),
            6 => self.apply_chaining_context(
                sub_off,
                glyphs,
                idx,
                gdef,
                lflag,
                mfs,
                max_len,
                next_lig_id,
                depth,
            ),
            8 => self
                .apply_reverse_chaining_single(sub_off, glyphs, idx, gdef, lflag, mfs)
                .then_some(1),
            _ => None,
        }
    }

    /// GSUB LookupType 1: Single Substitution (Format 1 delta, Format 2 array).
    fn apply_single(&self, sub_off: usize, glyphs: &mut [WorkGlyph], idx: usize) -> bool {
        let Some(sub) = self.data.get(sub_off..) else {
            return false;
        };
        let (Some(fmt), Some(cov_off)) = (read_u16(sub, 0), read_u16(sub, 2).map(usize::from))
        else {
            return false;
        };
        let Some(cov) = sub.get(cov_off..).and_then(Coverage::parse) else {
            return false;
        };
        let gid = glyphs[idx].gid;
        let Some(cov_idx) = cov.get(gid) else {
            return false;
        };
        match fmt {
            1 => {
                let Some(delta) = read_i16(sub, 4) else {
                    return false;
                };
                glyphs[idx].gid = (i32::from(gid) + i32::from(delta)) as u16;
                true
            }
            2 => {
                let Some(count) = read_u16(sub, 4) else {
                    return false;
                };
                if cov_idx >= count {
                    return false;
                }
                let Some(new_gid) = read_u16(sub, 6 + usize::from(cov_idx) * 2) else {
                    return false;
                };
                glyphs[idx].gid = new_gid;
                true
            }
            _ => false,
        }
    }

    /// GSUB LookupType 2: Multiple Substitution (1-to-N, inheriting originating cluster).
    fn apply_multiple(
        &self,
        sub_off: usize,
        glyphs: &mut Vec<WorkGlyph>,
        idx: usize,
        max_len: usize,
    ) -> Option<usize> {
        let sub = self.data.get(sub_off..)?;
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let cov_off = usize::from(read_u16(sub, 2)?);
        let cov = Coverage::parse(sub.get(cov_off..)?)?;
        let cov_idx = cov.get(glyphs[idx].gid)?;
        let seq_count = read_u16(sub, 4)?;
        if cov_idx >= seq_count {
            return None;
        }
        let seq_off = usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?);
        let seq = sub.get(seq_off..)?;
        let glyph_count = usize::from(read_u16(seq, 0)?);
        if glyph_count == 0 || 2 + glyph_count * 2 > seq.len() {
            return None;
        }
        if glyphs.len().saturating_add(glyph_count - 1) > max_len {
            return None;
        }
        let orig = glyphs[idx];
        let mut replacement = Vec::with_capacity(glyph_count);
        for i in 0..glyph_count {
            let new_gid = read_u16(seq, 2 + i * 2)?;
            let mut g = WorkGlyph::new(new_gid, orig.cluster, orig.flags);
            g.feature_mask = orig.feature_mask;
            replacement.push(g);
        }
        glyphs.splice(idx..=idx, replacement);
        Some(glyph_count)
    }

    /// GSUB LookupType 3: Alternate Substitution (selects first alternate index 0).
    fn apply_alternate(&self, sub_off: usize, glyphs: &mut [WorkGlyph], idx: usize) -> bool {
        let Some(sub) = self.data.get(sub_off..) else {
            return false;
        };
        if read_u16(sub, 0) != Some(1) {
            return false;
        }
        let Some(cov_off) = read_u16(sub, 2).map(usize::from) else {
            return false;
        };
        let Some(cov) = sub.get(cov_off..).and_then(Coverage::parse) else {
            return false;
        };
        let Some(cov_idx) = cov.get(glyphs[idx].gid) else {
            return false;
        };
        let Some(set_count) = read_u16(sub, 4) else {
            return false;
        };
        if cov_idx >= set_count {
            return false;
        }
        let Some(set_off) = read_u16(sub, 6 + usize::from(cov_idx) * 2).map(usize::from) else {
            return false;
        };
        let Some(alt_set) = sub.get(set_off..) else {
            return false;
        };
        let Some(alt_count) = read_u16(alt_set, 0) else {
            return false;
        };
        if alt_count == 0 {
            return false;
        }
        if let Some(alt_gid) = read_u16(alt_set, 2) {
            glyphs[idx].gid = alt_gid;
            return true;
        }
        false
    }

    /// GSUB LookupType 4: Ligature Substitution (N-to-1 with GDEF skip & cluster merging).
    #[allow(clippy::too_many_arguments)]
    fn apply_ligature(
        &self,
        sub_off: usize,
        glyphs: &mut Vec<WorkGlyph>,
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
        next_lig_id: &mut u16,
    ) -> Option<usize> {
        let sub = self.data.get(sub_off..)?;
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let cov_off = usize::from(read_u16(sub, 2)?);
        let cov = Coverage::parse(sub.get(cov_off..)?)?;
        let cov_idx = cov.get(glyphs[idx].gid)?;
        let set_count = read_u16(sub, 4)?;
        if cov_idx >= set_count {
            return None;
        }
        let set_off = usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?);
        let lig_set = sub.get(set_off..)?;
        let lig_count = usize::from(read_u16(lig_set, 0)?);

        for l_i in 0..lig_count {
            let lig_rel = usize::from(read_u16(lig_set, 2 + l_i * 2)?);
            let lig = lig_set.get(lig_rel..)?;
            let lig_gid = read_u16(lig, 0)?;
            let comp_count = usize::from(read_u16(lig, 2)?);
            if comp_count == 0 || 4 + (comp_count - 1) * 2 > lig.len() {
                continue;
            }

            // Match remaining components skipping ignored glyphs per GDEF LookupFlag
            let mut matched_indices = Vec::with_capacity(comp_count);
            matched_indices.push(idx);
            let mut cur = idx + 1;
            let mut ok = true;
            for c_i in 0..(comp_count - 1) {
                let want_gid = read_u16(lig, 4 + c_i * 2)?;
                while cur < glyphs.len() && gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
                    cur += 1;
                }
                if cur >= glyphs.len() || glyphs[cur].gid != want_gid {
                    ok = false;
                    break;
                }
                matched_indices.push(cur);
                cur += 1;
            }

            if ok {
                let min_cluster = matched_indices
                    .iter()
                    .map(|&m| glyphs[m].cluster)
                    .min()
                    .unwrap_or(glyphs[idx].cluster);
                let lig_id = *next_lig_id;
                *next_lig_id = next_lig_id.wrapping_add(1).max(1);

                glyphs[idx].gid = lig_gid;
                glyphs[idx].cluster = min_cluster;
                glyphs[idx].flags |= GLYPH_FLAG_IS_LIGATURE | GLYPH_FLAG_UNSAFE_TO_BREAK;
                glyphs[idx].lig_id = lig_id;
                glyphs[idx].lig_comp = 0;

                // Tag any intervening marks between matched components with lig_id + component index
                for comp_slot in 0..(matched_indices.len() - 1) {
                    let span_start = matched_indices[comp_slot] + 1;
                    let span_end = matched_indices[comp_slot + 1];
                    for g in &mut glyphs[span_start..span_end] {
                        if gdef.glyph_class(g.gid) == GlyphClass::Mark
                            || (g.flags & GLYPH_FLAG_IS_MARK) != 0
                        {
                            g.lig_id = lig_id;
                            g.lig_comp = comp_slot as u8;
                            g.cluster = min_cluster;
                        }
                    }
                }

                // Remove consumed component glyphs (in reverse order to keep indices stable)
                for &rem_idx in matched_indices[1..].iter().rev() {
                    glyphs.remove(rem_idx);
                }
                return Some(1);
            }
        }
        None
    }

    /// GSUB LookupType 5: Contextual Substitution (Formats 1, 2, 3).
    #[allow(clippy::too_many_arguments)]
    fn apply_context(
        &self,
        sub_off: usize,
        glyphs: &mut Vec<WorkGlyph>,
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
        max_len: usize,
        next_lig_id: &mut u16,
        depth: usize,
    ) -> Option<usize> {
        let sub = self.data.get(sub_off..)?;
        let fmt = read_u16(sub, 0)?;

        match fmt {
            1 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let cov = Coverage::parse(sub.get(cov_off..)?)?;
                let cov_idx = cov.get(glyphs[idx].gid)?;
                let set_count = read_u16(sub, 4)?;
                if cov_idx >= set_count {
                    return None;
                }
                let set_off = usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?);
                let rule_set = sub.get(set_off..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(rule_set, 2 + r * 2)?);
                    let rule = rule_set.get(r_off..)?;
                    let g_count = usize::from(read_u16(rule, 0)?);
                    let seq_count = usize::from(read_u16(rule, 2)?);
                    if g_count == 0 {
                        continue;
                    }
                    if let Some(positions) =
                        match_forward_gids(glyphs, idx, g_count - 1, &rule[4..], gdef, lflag, mfs)
                    {
                        let rec_off = 4 + (g_count - 1) * 2;
                        return self.apply_seq_lookup_records(
                            rule,
                            rec_off,
                            seq_count,
                            &positions,
                            glyphs,
                            gdef,
                            max_len,
                            next_lig_id,
                            depth + 1,
                        );
                    }
                }
                None
            }
            2 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let cov = Coverage::parse(sub.get(cov_off..)?)?;
                cov.get(glyphs[idx].gid)?;
                let class_def_off = usize::from(read_u16(sub, 4)?);
                let class_def = ClassDef::parse(sub.get(class_def_off..)?)?;
                let cls = class_def.get(glyphs[idx].gid);
                let set_count = read_u16(sub, 6)?;
                if cls >= set_count {
                    return None;
                }
                let set_off = usize::from(read_u16(sub, 8 + usize::from(cls) * 2)?);
                if set_off == 0 {
                    return None;
                }
                let rule_set = sub.get(set_off..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(rule_set, 2 + r * 2)?);
                    let rule = rule_set.get(r_off..)?;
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
                        &class_def,
                        gdef,
                        lflag,
                        mfs,
                    ) {
                        let rec_off = 4 + (g_count - 1) * 2;
                        return self.apply_seq_lookup_records(
                            rule,
                            rec_off,
                            seq_count,
                            &positions,
                            glyphs,
                            gdef,
                            max_len,
                            next_lig_id,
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
                self.apply_seq_lookup_records(
                    sub,
                    rec_off,
                    seq_count,
                    &positions,
                    glyphs,
                    gdef,
                    max_len,
                    next_lig_id,
                    depth + 1,
                )
            }
            _ => None,
        }
    }

    /// GSUB LookupType 6: Chaining Contextual Substitution (Formats 1, 2, 3).
    #[allow(clippy::too_many_arguments)]
    fn apply_chaining_context(
        &self,
        sub_off: usize,
        glyphs: &mut Vec<WorkGlyph>,
        idx: usize,
        gdef: &GdefTable<'_>,
        lflag: u16,
        mfs: Option<u16>,
        max_len: usize,
        next_lig_id: &mut u16,
        depth: usize,
    ) -> Option<usize> {
        let sub = self.data.get(sub_off..)?;
        let fmt = read_u16(sub, 0)?;

        match fmt {
            1 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let cov = Coverage::parse(sub.get(cov_off..)?)?;
                let cov_idx = cov.get(glyphs[idx].gid)?;
                let set_count = read_u16(sub, 4)?;
                if cov_idx >= set_count {
                    return None;
                }
                let set_off = usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?);
                let rule_set = sub.get(set_off..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(rule_set, 2 + r * 2)?);
                    let rule = rule_set.get(r_off..)?;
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
                    return self.apply_seq_lookup_records(
                        rule,
                        seq_off + 2,
                        seq_count,
                        &positions,
                        glyphs,
                        gdef,
                        max_len,
                        next_lig_id,
                        depth + 1,
                    );
                }
                None
            }
            2 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let cov = Coverage::parse(sub.get(cov_off..)?)?;
                cov.get(glyphs[idx].gid)?;
                let bt_cd = ClassDef::parse(sub.get(usize::from(read_u16(sub, 4)?)..)?)?;
                let in_cd = ClassDef::parse(sub.get(usize::from(read_u16(sub, 6)?)..)?)?;
                let la_cd = ClassDef::parse(sub.get(usize::from(read_u16(sub, 8)?)..)?)?;
                let set_count = read_u16(sub, 10)?;
                let cls = in_cd.get(glyphs[idx].gid);
                if cls >= set_count {
                    return None;
                }
                let set_off = usize::from(read_u16(sub, 12 + usize::from(cls) * 2)?);
                if set_off == 0 {
                    return None;
                }
                let rule_set = sub.get(set_off..)?;
                let rule_count = usize::from(read_u16(rule_set, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(rule_set, 2 + r * 2)?);
                    let rule = rule_set.get(r_off..)?;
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
                    return self.apply_seq_lookup_records(
                        rule,
                        seq_off + 2,
                        seq_count,
                        &positions,
                        glyphs,
                        gdef,
                        max_len,
                        next_lig_id,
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
                self.apply_seq_lookup_records(
                    sub,
                    seq_off + 2,
                    seq_count,
                    &positions,
                    glyphs,
                    gdef,
                    max_len,
                    next_lig_id,
                    depth + 1,
                )
            }
            _ => None,
        }
    }

    /// GSUB LookupType 8: Reverse Chaining Contextual Single Substitution (Format 1).
    fn apply_reverse_chaining_single(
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
        let Some(cov_off) = read_u16(sub, 2).map(usize::from) else {
            return false;
        };
        let Some(cov) = sub.get(cov_off..).and_then(Coverage::parse) else {
            return false;
        };
        let Some(cov_idx) = cov.get(glyphs[idx].gid) else {
            return false;
        };

        let Some(bt_count) = read_u16(sub, 4).map(usize::from) else {
            return false;
        };
        let la_off = 6 + bt_count * 2;
        let Some(la_count) = read_u16(sub, la_off).map(usize::from) else {
            return false;
        };
        let subst_off = la_off + 2 + la_count * 2;
        let Some(subst_count) = read_u16(sub, subst_off) else {
            return false;
        };
        if cov_idx >= subst_count {
            return false;
        }

        if !match_backtrack_coverages(glyphs, idx, bt_count, sub, 6, gdef, lflag, mfs) {
            return false;
        }
        if !match_lookahead_coverages(glyphs, idx, la_count, sub, la_off + 2, gdef, lflag, mfs) {
            return false;
        }
        if let Some(new_gid) = read_u16(sub, subst_off + 2 + usize::from(cov_idx) * 2) {
            glyphs[idx].gid = new_gid;
            return true;
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_seq_lookup_records(
        &self,
        container: &[u8],
        records_off: usize,
        seq_count: usize,
        positions: &[usize],
        glyphs: &mut Vec<WorkGlyph>,
        gdef: &GdefTable<'_>,
        max_len: usize,
        next_lig_id: &mut u16,
        depth: usize,
    ) -> Option<usize> {
        if depth >= MAX_RECURSION_DEPTH {
            return None;
        }
        let mut delta: isize = 0;
        for s in 0..seq_count {
            let rec = records_off + s * 4;
            let seq_idx = usize::from(read_u16(container, rec)?);
            let nested_lookup_idx = read_u16(container, rec + 2)?;
            let Some(&orig_pos) = positions.get(seq_idx) else {
                continue;
            };
            let target_pos = (orig_pos as isize + delta).max(0) as usize;
            if target_pos >= glyphs.len() {
                continue;
            }
            let before_len = glyphs.len();
            if let Some((nltype, nlflag, nmfs, nsubs)) = self.get_lookup(nested_lookup_idx) {
                for &nsub_off in &nsubs {
                    if let Some((et, eo)) = self.resolve_extension(nltype, nsub_off)
                        && self
                            .apply_subtable_at(
                                et,
                                eo,
                                glyphs,
                                target_pos,
                                gdef,
                                nlflag,
                                nmfs,
                                max_len,
                                next_lig_id,
                                depth,
                            )
                            .is_some()
                    {
                        break;
                    }
                }
            }
            let after_len = glyphs.len();
            delta += after_len as isize - before_len as isize;
        }
        Some(positions.len().max(1))
    }
}

// --- Shared contextual sequence matching helpers (reused by GPOS as well) ---

pub(crate) fn match_forward_gids(
    glyphs: &[WorkGlyph],
    start: usize,
    extra_count: usize,
    slice: &[u8],
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> Option<Vec<usize>> {
    let mut positions = Vec::with_capacity(extra_count + 1);
    positions.push(start);
    let mut cur = start + 1;
    for i in 0..extra_count {
        let want = read_u16(slice, i * 2)?;
        while cur < glyphs.len() && gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
            cur += 1;
        }
        if cur >= glyphs.len() || glyphs[cur].gid != want {
            return None;
        }
        positions.push(cur);
        cur += 1;
    }
    Some(positions)
}

pub(crate) fn match_backtrack_gids(
    glyphs: &[WorkGlyph],
    start: usize,
    bt_count: usize,
    slice: &[u8],
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> bool {
    let mut cur = start;
    for i in 0..bt_count {
        let Some(want) = read_u16(slice, i * 2) else {
            return false;
        };
        loop {
            if cur == 0 {
                return false;
            }
            cur -= 1;
            if !gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
                break;
            }
        }
        if glyphs[cur].gid != want {
            return false;
        }
    }
    true
}

pub(crate) fn match_lookahead_gids(
    glyphs: &[WorkGlyph],
    last_in: usize,
    la_count: usize,
    slice: &[u8],
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> bool {
    let mut cur = last_in + 1;
    for i in 0..la_count {
        let Some(want) = read_u16(slice, i * 2) else {
            return false;
        };
        while cur < glyphs.len() && gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
            cur += 1;
        }
        if cur >= glyphs.len() || glyphs[cur].gid != want {
            return false;
        }
        cur += 1;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn match_forward_classes(
    glyphs: &[WorkGlyph],
    start: usize,
    extra_count: usize,
    slice: &[u8],
    cd: &ClassDef<'_>,
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> Option<Vec<usize>> {
    let mut positions = Vec::with_capacity(extra_count + 1);
    positions.push(start);
    let mut cur = start + 1;
    for i in 0..extra_count {
        let want_cls = read_u16(slice, i * 2)?;
        while cur < glyphs.len() && gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
            cur += 1;
        }
        if cur >= glyphs.len() || cd.get(glyphs[cur].gid) != want_cls {
            return None;
        }
        positions.push(cur);
        cur += 1;
    }
    Some(positions)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn match_backtrack_classes(
    glyphs: &[WorkGlyph],
    start: usize,
    bt_count: usize,
    slice: &[u8],
    cd: &ClassDef<'_>,
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> bool {
    let mut cur = start;
    for i in 0..bt_count {
        let Some(want_cls) = read_u16(slice, i * 2) else {
            return false;
        };
        loop {
            if cur == 0 {
                return false;
            }
            cur -= 1;
            if !gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
                break;
            }
        }
        if cd.get(glyphs[cur].gid) != want_cls {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn match_lookahead_classes(
    glyphs: &[WorkGlyph],
    last_in: usize,
    la_count: usize,
    slice: &[u8],
    cd: &ClassDef<'_>,
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> bool {
    let mut cur = last_in + 1;
    for i in 0..la_count {
        let Some(want_cls) = read_u16(slice, i * 2) else {
            return false;
        };
        while cur < glyphs.len() && gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
            cur += 1;
        }
        if cur >= glyphs.len() || cd.get(glyphs[cur].gid) != want_cls {
            return false;
        }
        cur += 1;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn match_forward_coverages(
    glyphs: &[WorkGlyph],
    start: usize,
    in_count: usize,
    sub: &[u8],
    offsets_pos: usize,
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> Option<Vec<usize>> {
    let mut positions = Vec::with_capacity(in_count);
    let mut cur = start;
    for i in 0..in_count {
        if i > 0 {
            cur += 1;
            while cur < glyphs.len() && gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
                cur += 1;
            }
        }
        if cur >= glyphs.len() {
            return None;
        }
        let cov_off = usize::from(read_u16(sub, offsets_pos + i * 2)?);
        let cov = Coverage::parse(sub.get(cov_off..)?)?;
        cov.get(glyphs[cur].gid)?;
        positions.push(cur);
    }
    Some(positions)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn match_backtrack_coverages(
    glyphs: &[WorkGlyph],
    start: usize,
    bt_count: usize,
    sub: &[u8],
    offsets_pos: usize,
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> bool {
    let mut cur = start;
    for i in 0..bt_count {
        let Some(cov_off) = read_u16(sub, offsets_pos + i * 2).map(usize::from) else {
            return false;
        };
        let Some(cov) = sub.get(cov_off..).and_then(Coverage::parse) else {
            return false;
        };
        loop {
            if cur == 0 {
                return false;
            }
            cur -= 1;
            if !gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
                break;
            }
        }
        if cov.get(glyphs[cur].gid).is_none() {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn match_lookahead_coverages(
    glyphs: &[WorkGlyph],
    last_in: usize,
    la_count: usize,
    sub: &[u8],
    offsets_pos: usize,
    gdef: &GdefTable<'_>,
    lflag: u16,
    mfs: Option<u16>,
) -> bool {
    let mut cur = last_in + 1;
    for i in 0..la_count {
        let Some(cov_off) = read_u16(sub, offsets_pos + i * 2).map(usize::from) else {
            return false;
        };
        let Some(cov) = sub.get(cov_off..).and_then(Coverage::parse) else {
            return false;
        };
        while cur < glyphs.len() && gdef.should_ignore(glyphs[cur].gid, lflag, mfs) {
            cur += 1;
        }
        if cur >= glyphs.len() || cov.get(glyphs[cur].gid).is_none() {
            return false;
        }
        cur += 1;
    }
    true
}
