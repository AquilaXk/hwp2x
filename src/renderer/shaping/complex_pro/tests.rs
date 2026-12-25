//! Comprehensive unit tests for `complex_pro` (Wave 20):
//! - USE compact table classification, syllable state machine, dotted-circle recovery,
//!   canonical mark reordering, CGJ barriers, and feature masking
//! - Indic 9-script shaping: Devanagari Reph + pre-base matra reordering across single bases
//!   and half-form conjuncts, split vowel decomposition (Bengali/Tamil/Kannada/Malayalam/Oriya),
//!   First vs Last base selection
//! - SEA shaping: Thai `SARA AM` (`U+0E33`) & Lao `AM` (`U+0EB3`) canonical decomposition + tone
//!   mark reordering, Myanmar Kinzi & pre-base reordering, Khmer `Coeng + Ro` (`pref`) & split vowels
//! - Hangul Old Jamo (`ljmo`/`vjmo`/`tjmo`) masking & Bangjeom tone reordering
//! - Arabic Cursive joining (`isol`/`init`/`medi`/`fina`)
//! - Synthetic binary OpenType `GPOS` LookupTypes 3 (Cursive LTR & RTL chains), 4 (MarkToBase),
//!   5 (component-indexed MarkToLigature), 6 (recursive MarkToMark stacking), 7/8 (Context &
//!   Chaining Context), Anchor Formats 1/2/3, `Device` (2/4/8-bit ppem) & `VariationIndex`
//!   (`0x8000` -> `GDEF` v1.3 `ItemVariationStore`), and `GDEF` `MarkAttachClass`/`MarkGlyphSetsDef`
//! - Synthetic binary OpenType `MATH` table parsing (`MathConstants`, `MathGlyphInfo`, `MathVariants`),
//!   discrete size variant selection, and multi-part `(start, extender×k, mid, extender×k, end)`
//!   extensible brace & horizontal overbrace / radical assembly.

use super::*;
use crate::renderer::shaping::gdef::{
    LOOKUP_FLAG_IGNORE_MARKS, LOOKUP_FLAG_RIGHT_TO_LEFT, LOOKUP_FLAG_USE_MARK_FILTERING_SET,
};
use crate::renderer::shaping::{Direction, ShapingOptions};

// ============================================================================
// Synthetic Binary OpenType Table Builders (Test-Only)
// ============================================================================

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_tag(buf: &mut Vec<u8>, tag: [u8; 4]) {
    buf.extend_from_slice(&tag);
}

fn patch_u16(buf: &mut [u8], off: usize, v: u16) {
    let b = v.to_be_bytes();
    buf[off] = b[0];
    buf[off + 1] = b[1];
}

fn patch_u32(buf: &mut [u8], off: usize, v: u32) {
    let b = v.to_be_bytes();
    buf[off..off + 4].copy_from_slice(&b);
}

fn build_coverage_fmt1(gids: &[u16]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // format 1
    push_u16(&mut b, gids.len() as u16);
    for &g in gids {
        push_u16(&mut b, g);
    }
    b
}

fn build_classdef_fmt1(start_gid: u16, classes: &[u16]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // format 1
    push_u16(&mut b, start_gid);
    push_u16(&mut b, classes.len() as u16);
    for &c in classes {
        push_u16(&mut b, c);
    }
    b
}

fn build_anchor_fmt1(x: i16, y: i16) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1);
    push_i16(&mut b, x);
    push_i16(&mut b, y);
    b
}

fn build_anchor_fmt2(x: i16, y: i16, contour_pt: u16) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 2);
    push_i16(&mut b, x);
    push_i16(&mut b, y);
    push_u16(&mut b, contour_pt);
    b
}

fn build_anchor_fmt3(x: i16, y: i16, x_dev: Option<&[u8]>, y_dev: Option<&[u8]>) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 3);
    push_i16(&mut b, x);
    push_i16(&mut b, y);
    push_u16(&mut b, 0); // x_dev_off placeholder (6)
    push_u16(&mut b, 0); // y_dev_off placeholder (8)
    if let Some(xd) = x_dev {
        let off = b.len() as u16;
        patch_u16(&mut b, 6, off);
        b.extend_from_slice(xd);
    }
    if let Some(yd) = y_dev {
        let off = b.len() as u16;
        patch_u16(&mut b, 8, off);
        b.extend_from_slice(yd);
    }
    b
}

fn build_device_delta(start_size: u16, end_size: u16, format: u16, words: &[u16]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, start_size);
    push_u16(&mut b, end_size);
    push_u16(&mut b, format);
    for &w in words {
        push_u16(&mut b, w);
    }
    b
}

fn build_variation_index(outer: u16, inner: u16) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, outer);
    push_u16(&mut b, inner);
    push_u16(&mut b, DEVICE_FORMAT_VARIATION_INDEX);
    b
}

/// Build a minimal 1-axis, 1-region `ItemVariationStore` where region 0 peaks at `1.0`
/// (tent `0.0 -> 1.0 -> 1.0`) and `outer=0` holds `i16` deltas for each `inner` item.
fn build_single_axis_var_store(deltas: &[i16]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // format = 1
    push_u32(&mut b, 12); // regionListOffset = 12
    push_u16(&mut b, 1); // itemVariationDataCount = 1
    push_u32(&mut b, 0); // itemVariationDataOffsets[0] placeholder (at 8)

    // VariationRegionList at 12: 1 axis, 1 region: (start=0.0, peak=1.0, end=1.0)
    push_u16(&mut b, 1); // axisCount
    push_u16(&mut b, 1); // regionCount
    push_i16(&mut b, 0); // start = 0.0
    push_i16(&mut b, 16384); // peak = 1.0
    push_i16(&mut b, 16384); // end = 1.0

    let data_off = b.len() as u32;
    patch_u32(&mut b, 8, data_off);

    // ItemVariationData[0]
    push_u16(&mut b, deltas.len() as u16); // itemCount
    push_u16(&mut b, 1); // wordDeltaCount = 1 (i16)
    push_u16(&mut b, 1); // regionIndexCount = 1
    push_u16(&mut b, 0); // regionIndexes[0] = 0
    for &d in deltas {
        push_i16(&mut b, d);
    }
    b
}

/// Build an OpenType `GDEF` table (v1.0, v1.2 if `mark_sets.is_some()`, v1.3 if `var_store.is_some()`).
fn build_gdef_table(
    glyph_classes: Option<&[u8]>,
    mark_attach: Option<&[u8]>,
    mark_sets: Option<&[Vec<u8>]>,
    var_store: Option<&[u8]>,
) -> Vec<u8> {
    let minor: u16 = if var_store.is_some() {
        3
    } else if mark_sets.is_some() {
        2
    } else {
        0
    };
    let mut b = Vec::new();
    push_u16(&mut b, 1); // majorVersion
    push_u16(&mut b, minor);
    push_u16(&mut b, 0); // glyphClassDefOffset (4)
    push_u16(&mut b, 0); // attachListOffset (6)
    push_u16(&mut b, 0); // ligCaretListOffset (8)
    push_u16(&mut b, 0); // markAttachClassDefOffset (10)
    if minor >= 2 {
        push_u16(&mut b, 0); // markGlyphSetsDefOffset (12)
    }
    if minor >= 3 {
        push_u32(&mut b, 0); // itemVarStoreOffset (14)
    }

    if let Some(gc) = glyph_classes {
        let off = b.len() as u16;
        patch_u16(&mut b, 4, off);
        b.extend_from_slice(gc);
    }
    if let Some(ma) = mark_attach {
        let off = b.len() as u16;
        patch_u16(&mut b, 10, off);
        b.extend_from_slice(ma);
    }
    if let Some(sets) = mark_sets {
        let sets_off = b.len();
        patch_u16(&mut b, 12, sets_off as u16);
        let mut mgs = Vec::new();
        push_u16(&mut mgs, 1); // format = 1
        push_u16(&mut mgs, sets.len() as u16);
        let cov_offsets_start = mgs.len();
        for _ in sets {
            push_u32(&mut mgs, 0);
        }
        for (idx, cov) in sets.iter().enumerate() {
            let rel = mgs.len() as u32;
            patch_u32(&mut mgs, cov_offsets_start + idx * 4, rel);
            mgs.extend_from_slice(cov);
        }
        b.extend_from_slice(&mgs);
    }
    if let Some(vs) = var_store {
        let off = b.len() as u32;
        patch_u32(&mut b, 14, off);
        b.extend_from_slice(vs);
    }
    b
}

/// Build a minimal valid OpenType `GPOS` table containing one script (`DFLT`), one feature
/// (`feature_tag`), and the supplied list of `(lookup_type, lookup_flag, mark_filtering_set, subtable)`.
/// Only lookups whose indices are in `feature_lookups` are wired to the feature (so nested
/// contextual lookups can sit in the LookupList without firing independently!).
fn build_gpos_table(
    script_tag: [u8; 4],
    feature_tag: [u8; 4],
    feature_lookups: &[u16],
    lookups: &[(u16, u16, Option<u16>, Vec<u8>)],
) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // major
    push_u16(&mut b, 0); // minor
    push_u16(&mut b, 0); // scriptListOff (4)
    push_u16(&mut b, 0); // featureListOff (6)
    push_u16(&mut b, 0); // lookupListOff (8)

    // ScriptList
    let sl_off = b.len() as u16;
    patch_u16(&mut b, 4, sl_off);
    push_u16(&mut b, 1); // scriptCount
    push_tag(&mut b, script_tag);
    push_u16(&mut b, 8); // scriptOffset relative to ScriptList
    // Script table at sl_off + 8
    push_u16(&mut b, 4); // defaultLangSysOffset relative to Script
    push_u16(&mut b, 0); // langSysCount
    // Default LangSys at sl_off + 12
    push_u16(&mut b, 0); // lookupOrderOffset
    push_u16(&mut b, 0xFFFF); // requiredFeatureIndex
    push_u16(&mut b, 1); // featureIndexCount
    push_u16(&mut b, 0); // featureIndices[0] = 0

    // FeatureList
    let fl_off = b.len() as u16;
    patch_u16(&mut b, 6, fl_off);
    push_u16(&mut b, 1); // featureCount
    push_tag(&mut b, feature_tag);
    push_u16(&mut b, 8); // featureOffset relative to FeatureList
    // Feature table at fl_off + 8
    push_u16(&mut b, 0); // featureParamsOffset
    push_u16(&mut b, feature_lookups.len() as u16);
    for &l_idx in feature_lookups {
        push_u16(&mut b, l_idx);
    }

    // LookupList
    let ll_off = b.len();
    patch_u16(&mut b, 8, ll_off as u16);
    push_u16(&mut b, lookups.len() as u16);
    let lookup_offs_pos = b.len();
    for _ in lookups {
        push_u16(&mut b, 0);
    }

    for (idx, (ltype, lflag, mfs, subtable)) in lookups.iter().enumerate() {
        let l_start = b.len();
        patch_u16(&mut b, lookup_offs_pos + idx * 2, (l_start - ll_off) as u16);
        push_u16(&mut b, *ltype);
        push_u16(&mut b, *lflag);
        push_u16(&mut b, 1); // subTableCount = 1
        let sub_off_field = b.len();
        push_u16(&mut b, 0); // subtable offset placeholder
        if let Some(mfs_idx) = mfs {
            push_u16(&mut b, *mfs_idx);
        }
        let sub_start = b.len();
        patch_u16(&mut b, sub_off_field, (sub_start - l_start) as u16);
        b.extend_from_slice(subtable);
    }
    b
}

type CursiveEntry = (u16, Option<Vec<u8>>, Option<Vec<u8>>);

fn build_cursive_subtable(entries: &[CursiveEntry]) -> Vec<u8> {
    let gids: Vec<u16> = entries.iter().map(|&(g, _, _)| g).collect();
    let cov = build_coverage_fmt1(&gids);
    let mut b = Vec::new();
    push_u16(&mut b, 1); // format 1
    push_u16(&mut b, 0); // cov_off (2)
    push_u16(&mut b, entries.len() as u16);
    let rec_start = b.len();
    for _ in entries {
        push_u16(&mut b, 0); // entryAnchorOffset
        push_u16(&mut b, 0); // exitAnchorOffset
    }
    let cov_off = b.len() as u16;
    patch_u16(&mut b, 2, cov_off);
    b.extend_from_slice(&cov);

    for (i, (_, entry, exit)) in entries.iter().enumerate() {
        if let Some(ea) = entry {
            let off = b.len() as u16;
            patch_u16(&mut b, rec_start + i * 4, off);
            b.extend_from_slice(ea);
        }
        if let Some(xa) = exit {
            let off = b.len() as u16;
            patch_u16(&mut b, rec_start + i * 4 + 2, off);
            b.extend_from_slice(xa);
        }
    }
    b
}

fn build_mark_array(marks: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, marks.len() as u16);
    let rec_start = b.len();
    for &(_, cls, _) in marks {
        push_u16(&mut b, cls);
        push_u16(&mut b, 0); // anchor offset relative to MarkArray
    }
    for (i, (_, _, anchor)) in marks.iter().enumerate() {
        let off = b.len() as u16;
        patch_u16(&mut b, rec_start + i * 4 + 2, off);
        b.extend_from_slice(anchor);
    }
    b
}

fn build_base_or_mark2_array(class_count: u16, bases: &[(u16, Vec<Option<Vec<u8>>>)]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, bases.len() as u16);
    let cells_start = b.len();
    let cc = usize::from(class_count);
    for _ in 0..(bases.len() * cc) {
        push_u16(&mut b, 0);
    }
    for (bi, (_, anchors)) in bases.iter().enumerate() {
        for (ci, a_opt) in anchors.iter().enumerate() {
            if let Some(anchor) = a_opt {
                let off = b.len() as u16;
                patch_u16(&mut b, cells_start + (bi * cc + ci) * 2, off);
                b.extend_from_slice(anchor);
            }
        }
    }
    b
}

fn build_mark_to_base_subtable(
    class_count: u16,
    marks: &[(u16, u16, Vec<u8>)],
    bases: &[(u16, Vec<Option<Vec<u8>>>)],
) -> Vec<u8> {
    let mark_cov = build_coverage_fmt1(&marks.iter().map(|m| m.0).collect::<Vec<_>>());
    let base_cov = build_coverage_fmt1(&bases.iter().map(|b| b.0).collect::<Vec<_>>());
    let mark_arr = build_mark_array(marks);
    let base_arr = build_base_or_mark2_array(class_count, bases);

    let mut b = Vec::new();
    push_u16(&mut b, 1); // format 1
    push_u16(&mut b, 0); // markCovOff (2)
    push_u16(&mut b, 0); // baseCovOff (4)
    push_u16(&mut b, class_count);
    push_u16(&mut b, 0); // markArrOff (8)
    push_u16(&mut b, 0); // baseArrOff (10)

    let o1 = b.len() as u16;
    patch_u16(&mut b, 2, o1);
    b.extend_from_slice(&mark_cov);

    let o2 = b.len() as u16;
    patch_u16(&mut b, 4, o2);
    b.extend_from_slice(&base_cov);

    let o3 = b.len() as u16;
    patch_u16(&mut b, 8, o3);
    b.extend_from_slice(&mark_arr);

    let o4 = b.len() as u16;
    patch_u16(&mut b, 10, o4);
    b.extend_from_slice(&base_arr);
    b
}

type LigatureAnchorEntry = (u16, Vec<Vec<Option<Vec<u8>>>>);

fn build_mark_to_ligature_subtable(
    class_count: u16,
    marks: &[(u16, u16, Vec<u8>)],
    ligs: &[LigatureAnchorEntry],
) -> Vec<u8> {
    let mark_cov = build_coverage_fmt1(&marks.iter().map(|m| m.0).collect::<Vec<_>>());
    let lig_cov = build_coverage_fmt1(&ligs.iter().map(|l| l.0).collect::<Vec<_>>());
    let mark_arr = build_mark_array(marks);

    // Build LigatureArray
    let mut lig_arr = Vec::new();
    push_u16(&mut lig_arr, ligs.len() as u16);
    let lig_offs_start = lig_arr.len();
    for _ in ligs {
        push_u16(&mut lig_arr, 0);
    }
    let cc = usize::from(class_count);
    for (li, (_, comps)) in ligs.iter().enumerate() {
        let la_start = lig_arr.len();
        patch_u16(&mut lig_arr, lig_offs_start + li * 2, la_start as u16);
        let mut la = Vec::new();
        push_u16(&mut la, comps.len() as u16);
        let cells_start = la.len();
        for _ in 0..(comps.len() * cc) {
            push_u16(&mut la, 0);
        }
        for (comp_i, row) in comps.iter().enumerate() {
            for (ci, a_opt) in row.iter().enumerate() {
                if let Some(anchor) = a_opt {
                    let off = la.len() as u16;
                    patch_u16(&mut la, cells_start + (comp_i * cc + ci) * 2, off);
                    la.extend_from_slice(anchor);
                }
            }
        }
        lig_arr.extend_from_slice(&la);
    }

    let mut b = Vec::new();
    push_u16(&mut b, 1); // format 1
    push_u16(&mut b, 0); // markCovOff (2)
    push_u16(&mut b, 0); // ligCovOff (4)
    push_u16(&mut b, class_count);
    push_u16(&mut b, 0); // markArrOff (8)
    push_u16(&mut b, 0); // ligArrOff (10)

    let o1 = b.len() as u16;
    patch_u16(&mut b, 2, o1);
    b.extend_from_slice(&mark_cov);

    let o2 = b.len() as u16;
    patch_u16(&mut b, 4, o2);
    b.extend_from_slice(&lig_cov);

    let o3 = b.len() as u16;
    patch_u16(&mut b, 8, o3);
    b.extend_from_slice(&mark_arr);

    let o4 = b.len() as u16;
    patch_u16(&mut b, 10, o4);
    b.extend_from_slice(&lig_arr);
    b
}

fn build_single_pos_fmt1(gids: &[u16], x_placement: i16, y_placement: i16) -> Vec<u8> {
    let cov = build_coverage_fmt1(gids);
    let mut b = Vec::new();
    push_u16(&mut b, 1); // format 1
    push_u16(&mut b, 10); // cov_off
    push_u16(&mut b, 0x0003); // x_placement | y_placement
    push_i16(&mut b, x_placement);
    push_i16(&mut b, y_placement);
    b.extend_from_slice(&cov);
    b
}

fn build_chaining_context_fmt3(
    backtrack_gids: &[&[u16]],
    input_gids: &[&[u16]],
    lookahead_gids: &[&[u16]],
    seq_lookups: &[(u16, u16)],
) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 3); // format 3
    push_u16(&mut b, backtrack_gids.len() as u16);
    let bt_offs_pos = b.len();
    for _ in backtrack_gids {
        push_u16(&mut b, 0);
    }
    push_u16(&mut b, input_gids.len() as u16);
    let in_offs_pos = b.len();
    for _ in input_gids {
        push_u16(&mut b, 0);
    }
    push_u16(&mut b, lookahead_gids.len() as u16);
    let la_offs_pos = b.len();
    for _ in lookahead_gids {
        push_u16(&mut b, 0);
    }
    push_u16(&mut b, seq_lookups.len() as u16);
    for &(seq_idx, lookup_idx) in seq_lookups {
        push_u16(&mut b, seq_idx);
        push_u16(&mut b, lookup_idx);
    }

    for (i, gids) in backtrack_gids.iter().enumerate() {
        let off = b.len() as u16;
        patch_u16(&mut b, bt_offs_pos + i * 2, off);
        b.extend_from_slice(&build_coverage_fmt1(gids));
    }
    for (i, gids) in input_gids.iter().enumerate() {
        let off = b.len() as u16;
        patch_u16(&mut b, in_offs_pos + i * 2, off);
        b.extend_from_slice(&build_coverage_fmt1(gids));
    }
    for (i, gids) in lookahead_gids.iter().enumerate() {
        let off = b.len() as u16;
        patch_u16(&mut b, la_offs_pos + i * 2, off);
        b.extend_from_slice(&build_coverage_fmt1(gids));
    }
    b
}

fn serialize_construction(c: &MathGlyphConstruction) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 0); // glyphAssemblyOffset (0)
    push_u16(&mut b, c.variants.len() as u16);
    for v in &c.variants {
        push_u16(&mut b, v.variant_glyph);
        push_u16(&mut b, v.advance_measurement);
    }
    if let Some(ref asm) = c.glyph_assembly {
        let off = b.len() as u16;
        patch_u16(&mut b, 0, off);
        push_i16(&mut b, asm.italics_correction.value);
        push_u16(&mut b, asm.italics_correction.device_offset);
        push_u16(&mut b, asm.parts.len() as u16);
        for p in &asm.parts {
            push_u16(&mut b, p.glyph_id);
            push_u16(&mut b, p.start_connector_length);
            push_u16(&mut b, p.end_connector_length);
            push_u16(&mut b, p.full_advance);
            push_u16(&mut b, p.part_flags);
        }
    }
    b
}

fn build_math_table(
    min_overlap: u16,
    vert_constructions: &[(u16, MathGlyphConstruction)],
    horiz_constructions: &[(u16, MathGlyphConstruction)],
    axis_height: i16,
    fraction_rule_thickness: i16,
    italics_corrections: &[(u16, i16)],
) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // majorVersion
    push_u16(&mut b, 0); // minorVersion
    push_u16(&mut b, 0); // mathConstantsOffset (4)
    push_u16(&mut b, 0); // mathGlyphInfoOffset (6)
    push_u16(&mut b, 0); // mathVariantsOffset (8)

    // MathConstants (214 bytes)
    let c_off = b.len() as u16;
    patch_u16(&mut b, 4, c_off);
    let mut constants = vec![0u8; 214];
    patch_u16(&mut constants, 0, 70u16); // scriptPercentScaleDown = 70
    patch_u16(&mut constants, 2, 50u16); // scriptScriptPercentScaleDown = 50
    patch_u16(&mut constants, 12, axis_height as u16); // axisHeight (mvr 1 -> off 8+4=12)
    patch_u16(&mut constants, 8 + 34 * 4, fraction_rule_thickness as u16); // fractionRuleThickness
    patch_u16(&mut constants, 212, 60u16); // radicalDegreeBottomRaisePercent
    b.extend_from_slice(&constants);

    // MathGlyphInfo
    let gi_off = b.len() as u16;
    patch_u16(&mut b, 6, gi_off);
    let mut ginfo = Vec::new();
    push_u16(&mut ginfo, 0); // italicsCorrectionInfoOffset (0)
    push_u16(&mut ginfo, 0); // topAccentAttachmentOffset (2)
    push_u16(&mut ginfo, 0); // extendedShapeCoverageOffset (4)
    push_u16(&mut ginfo, 0); // mathKernInfoOffset (6)
    if !italics_corrections.is_empty() {
        let ic_off = ginfo.len() as u16;
        patch_u16(&mut ginfo, 0, ic_off);
        let ic_cov = build_coverage_fmt1(
            &italics_corrections
                .iter()
                .map(|&(g, _)| g)
                .collect::<Vec<_>>(),
        );
        let mut ic = Vec::new();
        push_u16(&mut ic, 0); // cov_off (0)
        push_u16(&mut ic, italics_corrections.len() as u16);
        for &(_, val) in italics_corrections {
            push_i16(&mut ic, val);
            push_u16(&mut ic, 0);
        }
        let cov_rel = ic.len() as u16;
        patch_u16(&mut ic, 0, cov_rel);
        ic.extend_from_slice(&ic_cov);
        ginfo.extend_from_slice(&ic);
    }
    b.extend_from_slice(&ginfo);

    // MathVariants
    let v_off = b.len() as u16;
    patch_u16(&mut b, 8, v_off);
    let mut mv = Vec::new();
    push_u16(&mut mv, min_overlap);
    push_u16(&mut mv, 0); // vertCovOff (2)
    push_u16(&mut mv, 0); // horizCovOff (4)
    push_u16(&mut mv, vert_constructions.len() as u16);
    push_u16(&mut mv, horiz_constructions.len() as u16);
    let v_offs_pos = mv.len();
    for _ in vert_constructions {
        push_u16(&mut mv, 0);
    }
    let h_offs_pos = mv.len();
    for _ in horiz_constructions {
        push_u16(&mut mv, 0);
    }

    if !vert_constructions.is_empty() {
        let vc_off = mv.len() as u16;
        patch_u16(&mut mv, 2, vc_off);
        mv.extend_from_slice(&build_coverage_fmt1(
            &vert_constructions
                .iter()
                .map(|(g, _)| *g)
                .collect::<Vec<_>>(),
        ));
    }
    if !horiz_constructions.is_empty() {
        let hc_off = mv.len() as u16;
        patch_u16(&mut mv, 4, hc_off);
        mv.extend_from_slice(&build_coverage_fmt1(
            &horiz_constructions
                .iter()
                .map(|(g, _)| *g)
                .collect::<Vec<_>>(),
        ));
    }
    for (i, (_, c)) in vert_constructions.iter().enumerate() {
        let off = mv.len() as u16;
        patch_u16(&mut mv, v_offs_pos + i * 2, off);
        mv.extend_from_slice(&serialize_construction(c));
    }
    for (i, (_, c)) in horiz_constructions.iter().enumerate() {
        let off = mv.len() as u16;
        patch_u16(&mut mv, h_offs_pos + i * 2, off);
        mv.extend_from_slice(&serialize_construction(c));
    }
    b.extend_from_slice(&mv);
    b
}

fn items_from_str(s: &str) -> Vec<ComplexGlyphItem> {
    s.char_indices()
        .enumerate()
        .map(|(ord, (byte_idx, ch))| {
            ComplexGlyphItem::new(ch, (ord as u16) + 10, byte_idx as u32, ord as u32)
        })
        .collect()
}

fn collect_chars(items: &[ComplexGlyphItem]) -> Vec<char> {
    items.iter().map(|g| g.codepoint).collect()
}

// ============================================================================
// Tests 1–5: Universal Shaping Engine (USE)
// ============================================================================

#[test]
fn test_01_use_table_sorted_and_categories() {
    assert!(use_engine::verify_use_table_sorted());

    assert_eq!(classify_use_char('\u{0F40}').category, UseCategory::B); // Tibetan KA
    assert_eq!(classify_use_char('\u{0F90}').category, UseCategory::SUB); // Tibetan subjoined KA
    assert_eq!(classify_use_char('\u{0F72}').category, UseCategory::V); // Tibetan vowel I
    assert_eq!(classify_use_char('\u{0F7E}').category, UseCategory::VM); // Tibetan Rjes Su Nga Ro
    assert_eq!(classify_use_char('\u{0F35}').category, UseCategory::FM); // Tibetan mark
    assert_eq!(classify_use_char('\u{0F20}').category, UseCategory::N); // Tibetan digit 0
    assert_eq!(classify_use_char('\u{1B03}').category, UseCategory::R); // Balinese SURANG (Repha)
    assert_eq!(classify_use_char('\u{1B44}').category, UseCategory::H); // Balinese ADEG ADEG
    assert_eq!(classify_use_char('\u{1B61}').category, UseCategory::S); // Balinese musical symbol
    assert_eq!(classify_use_char('\u{1B6B}').category, UseCategory::SM); // Balinese symbol modifier
    assert_eq!(classify_use_char('\u{1A60}').category, UseCategory::IS); // Tai Tham SAKOT
    assert_eq!(classify_use_char('\u{1107F}').category, UseCategory::HN); // Brahmi Number Joiner
    assert_eq!(classify_use_char('\u{034F}').category, UseCategory::CGJ);
    assert_eq!(classify_use_char('\u{200C}').category, UseCategory::ZWNJ);
    assert_eq!(classify_use_char('\u{200D}').category, UseCategory::ZWJ);
    assert_eq!(classify_use_char(DOTTED_CIRCLE).category, UseCategory::GB);
    assert_eq!(classify_use_char('\u{0950}').category, UseCategory::IND);
    assert_eq!(classify_use_char('A').category, UseCategory::O);
}

#[test]
fn test_02_use_syllable_state_machine_clusters() {
    // 1. Standard cluster (Tibetan KA + subjoined RA + vowel I + anusvara)
    let mut std_items = items_from_str("\u{0F40}\u{0FB2}\u{0F72}\u{0F7E}");
    let spans = segment_use_syllables(&mut std_items);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].kind, UseSyllableType::StandardCluster);
    assert_eq!(spans[0].end, 4);

    // 2. Virama-terminated cluster (Balinese KA + ADEG ADEG)
    let mut virama_items = items_from_str("\u{1B13}\u{1B44}");
    let v_spans = segment_use_syllables(&mut virama_items);
    assert_eq!(v_spans.len(), 1);
    assert_eq!(v_spans[0].kind, UseSyllableType::ViramaTerminatedCluster);

    // 3. Numeral cluster & number-joiner terminated cluster
    let mut num_items = items_from_str("\u{0967}\u{1107F}\u{0968} \u{0969}\u{1107F}");
    let n_spans = segment_use_syllables(&mut num_items);
    assert_eq!(n_spans.len(), 3);
    assert_eq!(n_spans[0].kind, UseSyllableType::NumberCluster);
    assert_eq!(n_spans[1].kind, UseSyllableType::NonCluster);
    assert_eq!(n_spans[2].kind, UseSyllableType::NumberJoinerTerminated);

    // 4. Symbol cluster (Balinese S + SM) & Independent cluster (Om U+0950)
    let mut sym_items = items_from_str("\u{1B61}\u{1B6B}\u{0950}");
    let s_spans = segment_use_syllables(&mut sym_items);
    assert_eq!(s_spans.len(), 2);
    assert_eq!(s_spans[0].kind, UseSyllableType::SymbolCluster);
    assert_eq!(s_spans[1].kind, UseSyllableType::IndependentCluster);
}

#[test]
fn test_03_use_dotted_circle_recovery_on_broken_clusters() {
    // Orphaned dependent Balinese pre-base vowel E (U+1B3E) + anusvara (U+1B02) with no base
    let mut items = items_from_str("\u{1B3E}\u{1B02}");
    let report = shape_use_sequence(&mut items, true, 999);

    assert_eq!(report.dotted_circles_inserted, 1);
    assert_eq!(report.syllables.len(), 1);
    assert_eq!(report.syllables[0].kind, UseSyllableType::BrokenCluster);
    assert!(report.syllables[0].has_dotted_circle);
    // After pre-base reordering, VPre (U+1B3E) moves left of the inserted dotted circle U+25CC!
    assert_eq!(
        collect_chars(&items),
        vec!['\u{1B3E}', DOTTED_CIRCLE, '\u{1B02}']
    );
    assert!(items[1].is_dotted_circle);
    assert_eq!(items[1].gid, 999);

    // Verify suppression when insert_dotted_circles == false
    let mut items_no_dc = items_from_str("\u{1B3E}\u{1B02}");
    let report_no_dc = shape_use_sequence(&mut items_no_dc, false, 999);
    assert_eq!(report_no_dc.dotted_circles_inserted, 0);
    assert!(!items_no_dc.iter().any(|g| g.is_dotted_circle));
}

#[test]
fn test_04_use_canonical_mark_reordering_and_cgj_barrier() {
    // Balinese consonant KA (U+1B13) + VM_Pst (U+1B04) + V_Abv (U+1B36) + V_Pre (U+1B3E)
    let mut items = items_from_str("\u{1B13}\u{1B04}\u{1B36}\u{1B3E}");
    let report = shape_use_sequence(&mut items, true, 0);
    assert!(report.reordered_count >= 2);
    // Canonical visual order: V_Pre (U+1B3E) -> Base (U+1B13) -> V_Abv (U+1B36) -> VM_Pst (U+1B04)
    assert_eq!(
        collect_chars(&items),
        vec!['\u{1B3E}', '\u{1B13}', '\u{1B36}', '\u{1B04}']
    );

    // CGJ barrier prevents marks after CGJ from crossing before marks ahead of CGJ
    let mut cgj_items = items_from_str("\u{1B13}\u{1B04}\u{034F}\u{1B36}");
    let _ = shape_use_sequence(&mut cgj_items, true, 0);
    assert_eq!(
        collect_chars(&cgj_items),
        vec!['\u{1B13}', '\u{1B04}', '\u{034F}', '\u{1B36}']
    );
}

#[test]
fn test_05_use_feature_masking_and_sinhala_split_vowel() {
    // Sinhala KA (U+0D9A) + split vowel KOMBUVA HAA AELA-PILLA (U+0DDC -> U+0DD9 + U+0DCF)
    let mut items = items_from_str("\u{0D9A}\u{0DDC}");
    let report = shape_use_sequence(&mut items, true, 0);
    assert_eq!(report.decomposed_count, 1);
    // U+0DD9 (VPre) reorders left of U+0D9A, while U+0DCF (VPst) stays on the right
    assert_eq!(
        collect_chars(&items),
        vec!['\u{0DD9}', '\u{0D9A}', '\u{0DCF}']
    );
    assert!(items[0].has_feature(FEAT_PREF));
    assert!(items[2].has_feature(FEAT_PSTF));

    // Javanese KA + PANGKON + TA + LAYAR (Repha) checks half/blwf/vatu/cjct/rphf masks
    let mut java = items_from_str("\u{A98F}\u{A9C0}\u{A9A0}\u{A982}");
    let _ = shape_use_sequence(&mut java, true, 0);
    assert!(
        java.iter()
            .any(|g| g.has_feature(FEAT_BLWF | FEAT_VATU | FEAT_CJCT))
    );
    assert!(
        java.iter()
            .any(|g| g.codepoint == '\u{A982}' && g.has_feature(FEAT_RPHF))
    );
}

// ============================================================================
// Tests 6–13: Indic (9 Scripts), SEA (Thai/Lao/Myanmar/Khmer), Old Hangul & Arabic
// ============================================================================

#[test]
fn test_06_devanagari_reph_detection_and_repositioning() {
    // Devanagari "र्कां" = RA (0930) + VIRAMA (094D) + KA (0915) + AA (093E) + ANUSVARA (0902)
    let mut items = items_from_str("\u{0930}\u{094D}\u{0915}\u{093E}\u{0902}");
    let report = shape_indic_sequence(&mut items, IndicScript::Devanagari, true, 0);

    assert_eq!(report.syllables.len(), 1);
    assert!(report.syllables[0].has_reph);
    // Devanagari Reph moves to AfterPost: KA -> AA -> (RA + VIRAMA) -> ANUSVARA
    assert_eq!(
        collect_chars(&items),
        vec!['\u{0915}', '\u{093E}', '\u{0930}', '\u{094D}', '\u{0902}']
    );
    assert!(items[2].has_feature(FEAT_RPHF));
    assert!(items[3].has_feature(FEAT_RPHF));
}

#[test]
fn test_07_devanagari_pre_base_matra_and_half_form_conjunct() {
    // Simple syllable: "कि" = KA (0915) + MATRA I (093F) -> [093F, 0915]
    let mut simple = items_from_str("\u{0915}\u{093F}");
    let r1 = shape_indic_sequence(&mut simple, IndicScript::Devanagari, true, 0);
    assert_eq!(collect_chars(&simple), vec!['\u{093F}', '\u{0915}']);
    assert!(r1.reordered_count >= 2);
    assert!(simple[0].has_feature(FEAT_PREF));

    // Half-form conjunct: "क्ति" = KA (0915) + VIRAMA (094D) + TA (0924) + MATRA I (093F)
    // Matra I must reorder left of the ENTIRE conjunct (before half-form KA)!
    let mut conj = items_from_str("\u{0915}\u{094D}\u{0924}\u{093F}");
    let r2 = shape_indic_sequence(&mut conj, IndicScript::Devanagari, true, 0);
    assert_eq!(r2.syllables.len(), 1);
    assert_eq!(
        collect_chars(&conj),
        vec!['\u{093F}', '\u{0915}', '\u{094D}', '\u{0924}']
    );
    assert!(conj[1].has_feature(FEAT_HALF));
    assert!(conj[2].has_feature(FEAT_HALF));
}

#[test]
fn test_08_indic_split_vowel_decomposition_across_scripts() {
    // Bengali KA (0995) + O (09CB -> 09C7 E + 09BE AA) => [09C7, 0995, 09BE]
    let mut beng = items_from_str("\u{0995}\u{09CB}");
    let rb = shape_indic_sequence(&mut beng, IndicScript::Bengali, true, 0);
    assert_eq!(rb.decomposed_count, 1);
    assert_eq!(
        collect_chars(&beng),
        vec!['\u{09C7}', '\u{0995}', '\u{09BE}']
    );

    // Tamil KA (0B95) + OO (0BCB -> 0BC7 + 0BBE) => [0BC7, 0B95, 0BBE]
    let mut taml = items_from_str("\u{0B95}\u{0BCB}");
    let rt = shape_indic_sequence(&mut taml, IndicScript::Tamil, true, 0);
    assert_eq!(rt.decomposed_count, 1);
    assert_eq!(
        collect_chars(&taml),
        vec!['\u{0BC7}', '\u{0B95}', '\u{0BBE}']
    );

    // Malayalam KA (0D15) + O (0D4A -> 0D46 + 0D3E) => [0D46, 0D15, 0D3E]
    let mut mlym = items_from_str("\u{0D15}\u{0D4A}");
    let rm = shape_indic_sequence(&mut mlym, IndicScript::Malayalam, true, 0);
    assert_eq!(rm.decomposed_count, 1);
    assert_eq!(
        collect_chars(&mlym),
        vec!['\u{0D46}', '\u{0D15}', '\u{0D3E}']
    );

    // Kannada 3-part OO (0CCB -> 0CC6 + 0CC2 + 0CD5)
    let mut knda = items_from_str("\u{0C95}\u{0CCB}");
    let rk = shape_indic_sequence(&mut knda, IndicScript::Kannada, true, 0);
    assert_eq!(rk.decomposed_count, 1);
    assert_eq!(
        collect_chars(&knda),
        vec!['\u{0C95}', '\u{0CC6}', '\u{0CC2}', '\u{0CD5}']
    );
}

#[test]
fn test_09_indic_first_vs_last_base_and_broken_syllable() {
    // Telugu uses BasePosition::First: KA + VIRAMA + TA -> KA is base (offset 0), TA gets blwf
    let mut telu = items_from_str("\u{0C15}\u{0C4D}\u{0C24}");
    let r = shape_indic_sequence(&mut telu, IndicScript::Telugu, true, 0);
    assert_eq!(r.syllables[0].base_offset, 0);
    assert!(telu[2].has_feature(FEAT_BLWF));

    // Orphaned Devanagari Matra I (U+093F) -> BrokenCluster inserts U+25CC and reorders I before U+25CC
    let mut broken = items_from_str("\u{093F}");
    let rb = shape_indic_sequence(&mut broken, IndicScript::Devanagari, true, 888);
    assert_eq!(rb.dotted_circles_inserted, 1);
    assert_eq!(collect_chars(&broken), vec!['\u{093F}', DOTTED_CIRCLE]);
    assert_eq!(broken[1].gid, 888);
}

#[test]
fn test_10_thai_sara_am_and_lao_am_canonical_decomposition() {
    // Thai "กำ" = KO KAI (0E01) + SARA AM (0E33) -> [0E01, 0E4D (NIKHAHIT), 0E32 (SARA AA)]
    let mut simple = items_from_str("\u{0E01}\u{0E33}");
    let r1 = shape_thai_lao_sequence(&mut simple, true, 0);
    assert_eq!(r1.decomposed_count, 1);
    assert_eq!(
        collect_chars(&simple),
        vec!['\u{0E01}', '\u{0E4D}', '\u{0E32}']
    );

    // Thai "ก่ำ" = KO KAI (0E01) + MAI EK (0E48) + SARA AM (0E33)
    // Must reorder NIKHAHIT before tone mark: [0E01, 0E4D, 0E48, 0E32]
    let mut with_tone = items_from_str("\u{0E01}\u{0E48}\u{0E33}");
    let r2 = shape_thai_lao_sequence(&mut with_tone, true, 0);
    assert_eq!(r2.decomposed_count, 1);
    assert_eq!(r2.reordered_count, 1);
    assert_eq!(
        collect_chars(&with_tone),
        vec!['\u{0E01}', '\u{0E4D}', '\u{0E48}', '\u{0E32}']
    );
    // All pieces belong to one unified cluster
    assert!(with_tone.iter().all(|g| g.cluster == with_tone[0].cluster));

    // Lao "ກ່ຳ" = KO (0E81) + MAI EK (0EC8) + AM (0EB3) -> [0E81, 0ECD, 0EC8, 0EB2]
    let mut lao = items_from_str("\u{0E81}\u{0EC8}\u{0EB3}");
    let r3 = shape_thai_lao_sequence(&mut lao, true, 0);
    assert_eq!(r3.decomposed_count, 1);
    assert_eq!(r3.reordered_count, 1);
    assert_eq!(
        collect_chars(&lao),
        vec!['\u{0E81}', '\u{0ECD}', '\u{0EC8}', '\u{0EB2}']
    );
}

#[test]
fn test_11_myanmar_kinzi_and_pre_base_vowel_medial_ra() {
    // Myanmar: Kinzi (NGA 1004 + ASAT 103A + VIRAMA 1039) + KA (1000) + MEDIAL RA (103C) + VOWEL E (1031)
    // Visual order: VPre (1031) -> MedialR (103C) -> Base (1000) -> Kinzi (1004, 103A, 1039)
    let mut items = items_from_str("\u{1004}\u{103A}\u{1039}\u{1000}\u{103C}\u{1031}");
    let report = shape_myanmar_sequence(&mut items, true, 0);
    assert_eq!(report.cluster_count, 1);
    assert_eq!(
        collect_chars(&items),
        vec![
            '\u{1031}', '\u{103C}', '\u{1000}', '\u{1004}', '\u{103A}', '\u{1039}'
        ]
    );
    assert!(items[0].has_feature(FEAT_PREF));
    assert!(items[1].has_feature(FEAT_PREF));
    assert!(items[3].has_feature(FEAT_RPHF));
}

#[test]
fn test_12_khmer_coeng_ro_pref_and_split_vowel() {
    // Khmer: KA (1780) + COENG (17D2) + RO (179A) + OO (17C4 -> 17C1 + 17B6)
    // Visual order: VPre (17C1) -> Coeng+Ro (17D2, 179A) -> Base (1780) -> AA (17B6)
    let mut items = items_from_str("\u{1780}\u{17D2}\u{179A}\u{17C4}");
    let report = shape_khmer_sequence(&mut items, true, 0);
    assert_eq!(report.decomposed_count, 1);
    assert_eq!(
        collect_chars(&items),
        vec!['\u{17C1}', '\u{17D2}', '\u{179A}', '\u{1780}', '\u{17B6}']
    );
    assert!(items[1].has_feature(FEAT_PREF));
    assert!(items[2].has_feature(FEAT_PREF));
}

#[test]
fn test_13_hangul_old_jamo_masking_and_bangjeom_tone() {
    // Archaic Hangul syllable: U+1140 (Old Chitueumsios) + U+119E (Araea) + U+11EB (Old Pansiots) + U+302E (Single Bangjeom)
    let mut items = items_from_str("\u{1140}\u{119E}\u{11EB}\u{302E}");
    let report = shape_hangul_jamo_sequence(&mut items, false);

    assert_eq!(report.syllable_count, 1);
    assert_eq!(report.archaic_syllables, 1);
    assert_eq!(report.tone_reordered, 1);
    // Bangjeom U+302E reorders to visual left edge of syllable!
    assert_eq!(
        collect_chars(&items),
        vec!['\u{302E}', '\u{1140}', '\u{119E}', '\u{11EB}']
    );
    assert!(items[1].has_feature(FEAT_LJMO) && !items[1].has_feature(FEAT_VJMO));
    assert!(items[2].has_feature(FEAT_VJMO) && !items[2].has_feature(FEAT_TJMO));
    assert!(items[3].has_feature(FEAT_TJMO) && !items[3].has_feature(FEAT_LJMO));

    // Modern Hangul syllable followed by archaic trailing jamo decomposes automatically
    let mut hybrid = items_from_str("\u{AC00}\u{11EB}"); // 가 + archaic T
    let r2 = shape_hangul_jamo_sequence(&mut hybrid, false);
    assert_eq!(r2.decomposed_syllables, 1);
    assert_eq!(
        collect_chars(&hybrid),
        vec!['\u{1100}', '\u{1161}', '\u{11EB}']
    );
    assert!(hybrid[0].has_feature(FEAT_LJMO));
    assert!(hybrid[1].has_feature(FEAT_VJMO));
    assert!(hybrid[2].has_feature(FEAT_TJMO));
}

// ============================================================================
// Tests 14–18: Synthetic Binary OpenType GPOS Anchors, Cursive & GDEF
// ============================================================================

#[test]
fn test_14_gpos_lookup3_cursive_ltr_and_rtl_chain_propagation() {
    // Build a 3-glyph CursivePos table (GIDs 10, 11, 12) for LTR chaining:
    // G10: adv=500, exit=(450, 100)
    // G11: adv=500, entry=(50, 20), exit=(450, 80)
    // G12: adv=500, entry=(40, 10)
    let sub_ltr = build_cursive_subtable(&[
        (10, None, Some(build_anchor_fmt1(450, 100))),
        (
            11,
            Some(build_anchor_fmt1(50, 20)),
            Some(build_anchor_fmt1(450, 80)),
        ),
        (12, Some(build_anchor_fmt1(40, 10)), None),
    ]);
    let gpos_ltr = build_gpos_table(*b"DFLT", *b"curs", &[0], &[(3, 0, None, sub_ltr)]);
    let eval_ltr = GposAnchorEvaluator::parse(&gpos_ltr).expect("parse LTR GPOS");

    let mut items_ltr = vec![
        ComplexGlyphItem::new('a', 10, 0, 0),
        ComplexGlyphItem::new('b', 11, 1, 1),
        ComplexGlyphItem::new('c', 12, 2, 2),
    ];
    for g in &mut items_ltr {
        g.x_advance = 500;
    }

    let stats_ltr = eval_ltr.apply_all_lookups(
        &mut items_ltr,
        &GdefContext::default(),
        Direction::Ltr,
        0,
        0,
        &[],
    );
    assert_eq!(stats_ltr.cursive_applied, 2);
    assert_eq!(stats_ltr.chains_resolved, 2);

    // Verify exact cumulative Y propagation & X anchor coincidence across the 3-glyph LTR chain!
    assert_eq!(items_ltr[0].x_advance, 450);
    assert_eq!(items_ltr[0].y_offset, 0);
    assert_eq!(items_ltr[1].x_offset, -50);
    assert_eq!(items_ltr[1].x_advance, 400); // 450 - 50
    assert_eq!(items_ltr[1].y_offset, 80); // 100 - 20
    assert_eq!(items_ltr[2].x_offset, -40);
    assert_eq!(items_ltr[2].y_offset, 150); // 80 + (80 - 10) = 150!

    // Now test RTL (`LOOKUP_FLAG_RIGHT_TO_LEFT`) Nastaliq-style cascading 3-glyph chain:
    // G10: adv=500, exit=(50, 100)
    // G11: adv=500, entry=(450, 20), exit=(40, 80)
    // G12: adv=500, entry=(460, 10)
    let sub_rtl = build_cursive_subtable(&[
        (10, None, Some(build_anchor_fmt1(50, 100))),
        (
            11,
            Some(build_anchor_fmt1(450, 20)),
            Some(build_anchor_fmt1(40, 80)),
        ),
        (12, Some(build_anchor_fmt1(460, 10)), None),
    ]);
    let gpos_rtl = build_gpos_table(
        *b"arab",
        *b"curs",
        &[0],
        &[(3, LOOKUP_FLAG_RIGHT_TO_LEFT, None, sub_rtl)],
    );
    let eval_rtl = GposAnchorEvaluator::parse(&gpos_rtl).expect("parse RTL GPOS");

    let mut items_rtl = vec![
        ComplexGlyphItem::new('\u{0628}', 10, 0, 0),
        ComplexGlyphItem::new('\u{0633}', 11, 2, 1),
        ComplexGlyphItem::new('\u{0645}', 12, 4, 2),
    ];
    for g in &mut items_rtl {
        g.x_advance = 500;
    }

    let stats_rtl = eval_rtl.apply_all_lookups(
        &mut items_rtl,
        &GdefContext::default(),
        Direction::Rtl,
        0,
        0,
        &[],
    );
    assert_eq!(stats_rtl.cursive_applied, 2);
    assert_eq!(stats_rtl.chains_resolved, 2);

    // Visual order [G12, G11, G10]: verify every exit anchor meets the next entry anchor exactly!
    assert_eq!(items_rtl[2].y_offset, 0);
    assert_eq!(items_rtl[1].y_offset, -70); // 10 - 80
    assert_eq!(items_rtl[0].y_offset, -150); // -70 + (20 - 100)
    assert_eq!(items_rtl[2].x_advance, 460);
    assert_eq!(items_rtl[1].x_advance, 410);
    assert_eq!(items_rtl[0].x_offset, -50);
    // Visual X check: G12 pen=0 entry=(460,10); G11 pen=460 exit=(460-40+40, -70+80)=(460,10)!
    let g11_pen = items_rtl[2].x_advance;
    assert_eq!(g11_pen + items_rtl[1].x_offset + 40, 460);
    assert_eq!(items_rtl[1].y_offset + 80, 10);
    // G11 entry = (460-40+450, -70+20) = (870, -50); G10 pen = 460+410 = 870, exit = (870-50+50, -150+100) = (870, -50)!
    let g10_pen = g11_pen + items_rtl[1].x_advance;
    assert_eq!(
        g10_pen + items_rtl[0].x_offset + 50,
        g11_pen + items_rtl[1].x_offset + 450
    );
    assert_eq!(items_rtl[0].y_offset + 100, items_rtl[1].y_offset + 20);
}

#[test]
fn test_15_gpos_lookup4_mark_to_base_and_gdef_mark_filtering_set() {
    // GID 10 = Base, GID 20 = Mark (in MarkGlyphSet 0, class 1), GID 21 = Mark (NOT in set 0, class 2)
    let gdef_bytes = build_gdef_table(
        Some(&build_classdef_fmt1(
            10,
            &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 3],
        )),
        Some(&build_classdef_fmt1(20, &[1, 2])),
        Some(&[build_coverage_fmt1(&[20])]),
        None,
    );
    let gdef = GdefContext::parse(&gdef_bytes).expect("parse GDEF v1.2");
    assert_eq!(
        gdef.glyph_class(10),
        crate::renderer::shaping::gdef::GlyphClass::Base
    );
    assert_eq!(
        gdef.glyph_class(20),
        crate::renderer::shaping::gdef::GlyphClass::Mark
    );
    assert_eq!(gdef.mark_attach_class(20), 1);
    assert_eq!(gdef.mark_attach_class(21), 2);
    assert!(gdef.is_in_mark_glyph_set(0, 20));
    assert!(!gdef.is_in_mark_glyph_set(0, 21));

    // MarkToBase subtable with MarkFilteringSet = 0: only GID 20 should attach (Format 2 anchor),
    // while GID 21 is filtered out by GDEF MarkGlyphSetsDef[0]!
    let sub = build_mark_to_base_subtable(
        1,
        &[
            (20, 0, build_anchor_fmt2(100, 50, 7)),
            (21, 0, build_anchor_fmt1(80, 40)),
        ],
        &[(10, vec![Some(build_anchor_fmt1(300, 700))])],
    );
    let gpos_bytes = build_gpos_table(
        *b"DFLT",
        *b"mark",
        &[0],
        &[(4, LOOKUP_FLAG_USE_MARK_FILTERING_SET, Some(0), sub)],
    );
    let eval = GposAnchorEvaluator::parse(&gpos_bytes).expect("parse GPOS");

    let mut items = vec![
        ComplexGlyphItem::new('a', 10, 0, 0),
        ComplexGlyphItem::new('\u{0301}', 20, 0, 1),
        ComplexGlyphItem::new('\u{0308}', 21, 0, 2),
    ];
    items[0].x_advance = 600;
    items[1].x_advance = 0;
    items[2].x_advance = 0;

    let stats = eval.apply_all_lookups(&mut items, &gdef, Direction::Ltr, 0, 0, &[]);
    assert_eq!(stats.mark_to_base_applied, 1);
    // Mark 20 visual anchor X: pen(600) + x_offset(-400) + mark_anchor(100) = 300 == base_anchor.x!
    assert_eq!(items[1].x_offset, -400);
    assert_eq!(items[1].y_offset, 650); // 700 - 50
    // Mark 21 was ignored by MarkGlyphSet 0
    assert_eq!(items[2].x_offset, 0);
    assert_eq!(items[2].y_offset, 0);
}

#[test]
fn test_16_gpos_lookup5_mark_to_ligature_component_indexed() {
    // GID 50 = 2-component Ligature (lig_id = 1), GID 20 = Mark on comp 0, GID 21 = Mark on comp 1
    let gdef_bytes = build_gdef_table(
        Some(&build_classdef_fmt1(
            20,
            &[
                3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 2,
            ],
        )),
        None,
        None,
        None,
    );
    let gdef = GdefContext::parse(&gdef_bytes).expect("parse GDEF");

    let sub = build_mark_to_ligature_subtable(
        1,
        &[
            (20, 0, build_anchor_fmt1(50, 0)),
            (21, 0, build_anchor_fmt1(50, 0)),
        ],
        &[(
            50,
            vec![
                vec![Some(build_anchor_fmt1(200, 720))], // component 0 anchor
                vec![Some(build_anchor_fmt1(750, 680))], // component 1 anchor
            ],
        )],
    );
    let gpos_bytes = build_gpos_table(*b"DFLT", *b"mark", &[0], &[(5, 0, None, sub)]);
    let eval = GposAnchorEvaluator::parse(&gpos_bytes).expect("parse GPOS");

    let mut lig = ComplexGlyphItem::new('L', 50, 0, 0);
    lig.x_advance = 1000;
    lig.lig_id = 1;
    let mut m0 = ComplexGlyphItem::new('\u{0301}', 20, 0, 1);
    m0.lig_id = 1;
    m0.lig_comp = 0;
    let mut m1 = ComplexGlyphItem::new('\u{0302}', 21, 0, 2);
    m1.lig_id = 1;
    m1.lig_comp = 1;

    let mut items = vec![lig, m0, m1];
    let stats = eval.apply_all_lookups(&mut items, &gdef, Direction::Ltr, 0, 0, &[]);
    assert_eq!(stats.mark_to_ligature_applied, 2);

    // Comp 0 mark: local (200-50, 720-0) = (150, 720) - lig_adv(1000) => (-850, 720)
    assert_eq!(items[1].x_offset, -850);
    assert_eq!(items[1].y_offset, 720);
    // Comp 1 mark: local (750-50, 680-0) = (700, 680) - lig_adv(1000) => (-300, 680)
    assert_eq!(items[2].x_offset, -300);
    assert_eq!(items[2].y_offset, 680);
}

#[test]
fn test_17_gpos_lookup6_mark_to_mark_recursive_stacking_chain() {
    // Chain: Base(10, adv=600) <- Mark1(20) <- Mark2(21) <- Mark3(22)
    let gdef_bytes = build_gdef_table(
        Some(&build_classdef_fmt1(
            10,
            &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 3, 3],
        )),
        None,
        None,
        None,
    );
    let gdef = GdefContext::parse(&gdef_bytes).expect("parse GDEF");

    // Lookup 0 (MarkToBase): Mark1(20) attaches to Base(10) at (300, 700) with mark anchor (100, 0)
    let m2b = build_mark_to_base_subtable(
        1,
        &[(20, 0, build_anchor_fmt1(100, 0))],
        &[(10, vec![Some(build_anchor_fmt1(300, 700))])],
    );
    // Lookup 1 (MarkToMark):
    // Mark2(21) attaches to Mark1(20) top (100, 200) via (80, 0) -> delta (+20, +200)
    // Mark3(22) attaches to Mark2(21) top (80, 180) via (60, 0)  -> delta (+20, +180)
    let m2m = build_mark_to_base_subtable(
        1,
        &[
            (21, 0, build_anchor_fmt1(80, 0)),
            (22, 0, build_anchor_fmt1(60, 0)),
        ],
        &[
            (20, vec![Some(build_anchor_fmt1(100, 200))]),
            (21, vec![Some(build_anchor_fmt1(80, 180))]),
        ],
    );
    let gpos_bytes = build_gpos_table(
        *b"DFLT",
        *b"mkmk",
        &[0, 1],
        &[(4, 0, None, m2b), (6, 0, None, m2m)],
    );
    let eval = GposAnchorEvaluator::parse(&gpos_bytes).expect("parse GPOS");

    let mut items = vec![
        ComplexGlyphItem::new('e', 10, 0, 0),
        ComplexGlyphItem::new('\u{0302}', 20, 0, 1),
        ComplexGlyphItem::new('\u{0301}', 21, 0, 2),
        ComplexGlyphItem::new('\u{0307}', 22, 0, 3),
    ];
    items[0].x_advance = 600;

    let stats = eval.apply_all_lookups(&mut items, &gdef, Direction::Ltr, 0, 0, &[]);
    assert_eq!(stats.mark_to_base_applied, 1);
    assert_eq!(stats.mark_to_mark_applied, 2);
    assert_eq!(stats.chains_resolved, 3);

    // Check transitive stacked coordinates:
    // Mark1: x = 300 - 100 - 600 = -400, y = 700
    assert_eq!((items[1].x_offset, items[1].y_offset), (-400, 700));
    // Mark2: x = -400 + (100 - 80) = -380, y = 700 + 200 = 900
    assert_eq!((items[2].x_offset, items[2].y_offset), (-380, 900));
    // Mark3: x = -380 + (80 - 60) = -360, y = 900 + 180 = 1080
    assert_eq!((items[3].x_offset, items[3].y_offset), (-360, 1080));
}

#[test]
fn test_18_gpos_anchor_fmt3_device_variation_and_chaining_context() {
    // 1. Device Table 2-bit, 4-bit, 8-bit signed deltas
    // 4-bit format=2, ppem 12..=15, deltas = [+3, -2, +7, -8] -> 0x3E78
    let dev_4bit = build_device_delta(12, 15, 2, &[0x3E78]);
    let parsed_4 = DeviceTable::parse(&dev_4bit, 0);
    // Note: off==0 returns None by OpenType null-offset convention; wrap with 2-byte prefix
    let mut wrapped_4 = vec![0u8, 0u8];
    wrapped_4.extend_from_slice(&dev_4bit);
    assert!(parsed_4.is_none());
    let d4 = DeviceTable::parse(&wrapped_4, 2).expect("parse 4-bit DeviceTable");
    assert_eq!(d4.evaluate(12, None, &[]), 3);
    assert_eq!(d4.evaluate(13, None, &[]), -2);
    assert_eq!(d4.evaluate(14, None, &[]), 7);
    assert_eq!(d4.evaluate(15, None, &[]), -8);
    assert_eq!(d4.evaluate(16, None, &[]), 0);

    // 2-bit format=1, ppem 10..=13, deltas = [+1, -1, -2, 0] -> binary 01_11_10_00_0000_0000 = 0x7800
    let mut wrapped_2 = vec![0u8, 0u8];
    wrapped_2.extend_from_slice(&build_device_delta(10, 13, 1, &[0x7800]));
    let d2 = DeviceTable::parse(&wrapped_2, 2).expect("parse 2-bit DeviceTable");
    assert_eq!(d2.evaluate(10, None, &[]), 1);
    assert_eq!(d2.evaluate(11, None, &[]), -1);
    assert_eq!(d2.evaluate(12, None, &[]), -2);
    assert_eq!(d2.evaluate(13, None, &[]), 0);

    // 2. Anchor Format 3 with VariationIndex (0x8000) resolved against GDEF v1.3 ItemVariationStore!
    let var_store_bytes = build_single_axis_var_store(&[40, -60]); // (0,0) -> +40, (0,1) -> -60
    let gdef_v13_bytes = build_gdef_table(
        Some(&build_classdef_fmt1(10, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3])),
        None,
        None,
        Some(&var_store_bytes),
    );
    let gdef_v13 = GdefContext::parse(&gdef_v13_bytes).expect("parse GDEF v1.3");
    assert!(gdef_v13.var_store().is_some());

    let var_anchor = build_anchor_fmt3(
        300,
        700,
        Some(&build_variation_index(0, 0)),
        Some(&build_variation_index(0, 1)),
    );
    let mut wrapped_anchor = vec![0u8, 0u8];
    wrapped_anchor.extend_from_slice(&var_anchor);
    let anchor = AnchorTable::parse(&wrapped_anchor, 2).expect("parse Anchor Format 3");

    let ctx_half = AnchorEvalContext {
        ppem_x: 16,
        ppem_y: 16,
        variation_coords: &[0.5],
        var_store: gdef_v13.var_store(),
    };
    // At coord=0.5: x = 300 + 0.5*40 = 320, y = 700 + 0.5*(-60) = 670!
    assert_eq!(anchor.resolve(&ctx_half), (320, 670));

    // 3. LookupType 8 ChainingContextPos Format 3 triggering nested Lookup 1 (SinglePos)
    // Only when GID 10 is preceded by GID 5 and followed by GID 15!
    let nested_single = build_single_pos_fmt1(&[10], 25, -15);
    let chain_ctx = build_chaining_context_fmt3(&[&[5]], &[&[10]], &[&[15]], &[(0, 1)]);
    let gpos_ctx = build_gpos_table(
        *b"DFLT",
        *b"dist",
        &[0], // Only run ChainingContext lookup 0; lookup 1 runs ONLY via sequence record!
        &[
            (8, LOOKUP_FLAG_IGNORE_MARKS, None, chain_ctx),
            (1, 0, None, nested_single),
        ],
    );
    let eval_ctx = GposAnchorEvaluator::parse(&gpos_ctx).expect("parse ChainingContext GPOS");

    let mut items = vec![
        ComplexGlyphItem::new('x', 5, 0, 0),
        ComplexGlyphItem::new('y', 10, 1, 1),
        ComplexGlyphItem::new('z', 15, 2, 2),
        ComplexGlyphItem::new('y', 10, 3, 3), // Not followed by 15 -> must NOT shift
    ];
    let lookups = eval_ctx.collect_lookups(&[*b"DFLT"], None, &[*b"dist"]);
    let stats = eval_ctx.apply_lookups(&lookups, &mut items, &gdef_v13, Direction::Ltr, 0, 0, &[]);
    assert_eq!(stats.context_applied, 1);
    assert_eq!(stats.single_applied, 1);
    assert_eq!((items[1].x_offset, items[1].y_offset), (25, -15));
    assert_eq!((items[3].x_offset, items[3].y_offset), (0, 0));
}

// ============================================================================
// Tests 19–22: OpenType MATH Extensible Glyph Assembler & Engine Orchestration
// ============================================================================

#[test]
fn test_19_math_table_constants_and_discrete_size_variants() {
    let paren_construction = MathGlyphConstruction {
        glyph_assembly: None,
        variants: vec![
            MathGlyphVariantRecord {
                variant_glyph: 100,
                advance_measurement: 1000,
            },
            MathGlyphVariantRecord {
                variant_glyph: 101,
                advance_measurement: 1600,
            },
            MathGlyphVariantRecord {
                variant_glyph: 102,
                advance_measurement: 2400,
            },
        ],
    };
    let math_bytes = build_math_table(
        80,
        &[(40, paren_construction)],
        &[],
        250, // axisHeight
        60,  // fractionRuleThickness
        &[(101, 45)],
    );

    let table = MathTable::parse(&math_bytes).expect("parse MATH table");
    let constants = table.constants().expect("parse MathConstants");
    assert_eq!(constants.script_percent_scale_down, 70);
    assert_eq!(constants.axis_height, 250);
    assert_eq!(constants.fraction_rule_thickness, 60);

    let assembler = MathGlyphAssembler::new(table);
    // Requesting 1450 selects exact smallest variant >= 1450 (GID 101, advance 1600, italics 45)
    let res = assembler
        .assemble(40, MathAxis::Vertical, 1450)
        .expect("assemble discrete variant");
    assert_eq!(
        res,
        AssembledMathGlyph::SingleVariant {
            gid: 101,
            advance: 1600,
            italics_correction: 45,
        }
    );
}

#[test]
fn test_20_math_vertical_brace_multi_extender_symmetric_assembly() {
    // Classic 5-part extensible vertical left brace `{`:
    // (bottom=201, ext=202×k, mid=203, ext=202×k, top=204)
    let brace_construction = MathGlyphConstruction {
        variants: vec![MathGlyphVariantRecord {
            variant_glyph: 200,
            advance_measurement: 1200,
        }],
        glyph_assembly: Some(GlyphAssembly {
            italics_correction: MathValueRecord {
                value: 35,
                device_offset: 0,
            },
            parts: vec![
                GlyphPartRecord {
                    glyph_id: 201,
                    start_connector_length: 0,
                    end_connector_length: 120,
                    full_advance: 450,
                    part_flags: 0,
                },
                GlyphPartRecord {
                    glyph_id: 202,
                    start_connector_length: 120,
                    end_connector_length: 120,
                    full_advance: 350,
                    part_flags: MATH_PART_FLAG_EXTENDER,
                },
                GlyphPartRecord {
                    glyph_id: 203,
                    start_connector_length: 120,
                    end_connector_length: 120,
                    full_advance: 500,
                    part_flags: 0,
                },
                GlyphPartRecord {
                    glyph_id: 202,
                    start_connector_length: 120,
                    end_connector_length: 120,
                    full_advance: 350,
                    part_flags: MATH_PART_FLAG_EXTENDER,
                },
                GlyphPartRecord {
                    glyph_id: 204,
                    start_connector_length: 120,
                    end_connector_length: 0,
                    full_advance: 450,
                    part_flags: 0,
                },
            ],
        }),
    };

    let math_bytes = build_math_table(50, &[(123, brace_construction)], &[], 250, 60, &[]);
    let assembled =
        ComplexScriptEngine::assemble_math_glyph(&math_bytes, 123, MathAxis::Vertical, 2400)
            .expect("assemble tall vertical brace");

    match assembled {
        AssembledMathGlyph::MultiPartAssembly {
            axis,
            ref parts,
            total_advance,
            italics_correction,
            extender_repeats,
            min_overlap,
        } => {
            assert_eq!(axis, MathAxis::Vertical);
            assert_eq!(italics_correction, 35);
            // With k=2: parts = [201, 202, 202, 203, 202, 202, 204] (7 parts, 6 joints)
            // sum_adv = 450 + 4*350 + 500 + 450 = 2800; min_ov_sum = 6*50 = 300 -> max_span = 2500 >= 2400!
            assert_eq!(extender_repeats, 2);
            assert_eq!(parts.len(), 7);
            assert_eq!(
                parts.iter().map(|p| p.gid).collect::<Vec<_>>(),
                vec![201, 202, 202, 203, 202, 202, 204]
            );
            // Water-filling overlap solver distributes the 100-unit excess across the 6 joints
            // so the total advance hits 2400 EXACTLY while staying within [50, 120]!
            assert_eq!(total_advance, 2400);
            assert!(min_overlap >= 50);
            for part in &parts[1..] {
                assert!((50..=120).contains(&part.overlap_with_prev));
            }
            // Verify monotonic upward positions and exact end coordinate
            for win in parts.windows(2) {
                assert!(win[1].position > win[0].position);
                assert_eq!(
                    win[1].position,
                    win[0].position + i32::from(win[0].advance)
                        - i32::from(win[1].overlap_with_prev)
                );
            }
            let last = parts.last().expect("non-empty parts");
            assert_eq!(last.position + i32::from(last.advance), 2400);
        }
        other => panic!("expected MultiPartAssembly, got {other:?}"),
    }
}

#[test]
fn test_21_math_horizontal_overbrace_and_buffer_emission() {
    // Horizontal extensible right arrow `⟶`: (extender=301×k, arrowhead=302)
    let arrow_construction = MathGlyphConstruction {
        variants: vec![],
        glyph_assembly: Some(GlyphAssembly {
            italics_correction: MathValueRecord::default(),
            parts: vec![
                GlyphPartRecord {
                    glyph_id: 301,
                    start_connector_length: 100,
                    end_connector_length: 100,
                    full_advance: 400,
                    part_flags: MATH_PART_FLAG_EXTENDER,
                },
                GlyphPartRecord {
                    glyph_id: 302,
                    start_connector_length: 100,
                    end_connector_length: 0,
                    full_advance: 500,
                    part_flags: 0,
                },
            ],
        }),
    };

    let math_bytes = build_math_table(60, &[], &[(90, arrow_construction)], 250, 60, &[]);
    let assembled =
        ComplexScriptEngine::assemble_math_glyph(&math_bytes, 90, MathAxis::Horizontal, 1480)
            .expect("assemble horizontal arrow");

    assert_eq!(assembled.total_advance(), 1480);
    let mut buf = crate::renderer::shaping::ShapedGlyphBuffer::with_capacity(8);
    assembled.emit_to_buffer(0, 1000, &mut buf);
    assert_eq!(buf.len(), assembled.part_count());
    assert_eq!(buf.total_x_advance(), 1480);
}

#[test]
fn test_22_complex_script_engine_unified_routing_and_arabic_joining() {
    let engine = ComplexScriptEngine::new();
    let opts = ShapingOptions::default();

    // Verify unified script router classification across all 8 complex script routes
    assert_eq!(
        ComplexScriptEngine::detect_script_router("कि").1,
        ComplexScriptRouter::Indic(IndicScript::Devanagari)
    );
    assert_eq!(
        ComplexScriptEngine::detect_script_router("\u{0F40}\u{0F72}").1,
        ComplexScriptRouter::Use
    );
    assert_eq!(
        ComplexScriptEngine::detect_script_router("\u{1780}\u{17D2}\u{179A}").1,
        ComplexScriptRouter::Khmer
    );
    assert_eq!(
        ComplexScriptEngine::detect_script_router("\u{1000}\u{1031}").1,
        ComplexScriptRouter::Myanmar
    );
    assert_eq!(
        ComplexScriptEngine::detect_script_router("\u{0E01}\u{0E33}").1,
        ComplexScriptRouter::ThaiLao
    );
    assert_eq!(
        ComplexScriptEngine::detect_script_router("\u{1140}\u{119E}").1,
        ComplexScriptRouter::HangulJamo
    );
    assert_eq!(
        ComplexScriptEngine::detect_script_router("\u{0628}\u{0633}\u{0645}").1,
        ComplexScriptRouter::ArabicCursive
    );
    assert_eq!(
        ComplexScriptEngine::detect_script_router("\u{222B}").1,
        ComplexScriptRouter::MathAssembly
    );

    // End-to-end Arabic cursive shaping: Beh (dual) + Seen (dual) + Alef (right) + Meem (dual)
    // Joining forms: Beh=init, Seen=medi, Alef=fina, Meem=isol!
    let res = engine.shape_complex("\u{0628}\u{0633}\u{0627}\u{0645}", &opts, None, None, None);
    assert_eq!(res.router, ComplexScriptRouter::ArabicCursive);
    assert_eq!(res.direction, Direction::Rtl);
    assert!(res.glyphs[0].has_feature(FEAT_INIT));
    assert!(res.glyphs[1].has_feature(FEAT_MEDI));
    assert!(res.glyphs[2].has_feature(FEAT_FINA));
    assert!(res.glyphs[3].has_feature(FEAT_ISOL));
    // RTL buffer emission reversed clusters visually: [Meem, Alef, Seen, Beh]
    assert_eq!(res.buffer.len(), 4);
    assert!(res.buffer.clusters[0] > res.buffer.clusters[3]);
}
