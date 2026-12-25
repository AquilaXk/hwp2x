//! Pure-Rust 10-table TrueType font subsetter (Wave 12).
//!
//! Supports standalone `.ttf` and TrueType Collection (`.ttc`) extraction,
//! BFS composite-glyph transitive closure, dense GID remapping preserving `.notdef` at GID `0`,
//! and deterministic 10-table SFNT assembly (`OS/2`, `cmap`, `glyf`, `head`, `hhea`, `hmtx`,
//! `loca`, `maxp`, `name`, `post`) with valid big-endian `u32` checksums and `checkSumAdjustment`.

pub mod closure;
pub mod glyf;
pub mod sfnt;
pub mod tables;

#[cfg(test)]
mod tests;

use closure::{LocaOffsets, compute_glyph_closure, resolve_codepoints_from_cmap};
use glyf::rebuild_glyf_and_loca;
use sfnt::{SfntFace, SfntFlavor, assemble_sfnt, compute_subset_tag, read_i16_be, read_u16_be};
use std::collections::BTreeMap;
use tables::{
    rebuild_cmap, rebuild_head, rebuild_hhea_and_hmtx, rebuild_maxp, rebuild_name, rebuild_os2,
    rebuild_post,
};

pub use sfnt::SubsetError;

/// Configuration options controlling TrueType subsetting behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubsetOptions {
    /// Strip TrueType bytecode instructions from `glyf` records (default: `true` for 10-table SFNT).
    pub strip_hints: bool,
    /// Honor `OS/2.fsType == 0x0002` (Restricted License) by rejecting subsetting when `false`.
    /// Defaults to `true` (permitting preview/print embedding unless strictly disabled).
    pub allow_restricted_license: bool,
    /// Always include the space glyph (`U+0020`) when present in the source font.
    pub retain_space: bool,
}

impl Default for SubsetOptions {
    fn default() -> Self {
        Self {
            strip_hints: true,
            allow_restricted_license: true,
            retain_space: true,
        }
    }
}

/// Complete subsetted TrueType font artifact and deterministic GID/Unicode mappings.
#[derive(Debug, Clone)]
pub struct SubsetResult {
    /// Complete valid 10-table TrueType SFNT binary.
    pub ttf_bytes: Vec<u8>,
    /// Mapping from original source GID -> new dense subset GID (`0 -> 0` always preserved).
    pub gid_map: BTreeMap<u16, u16>,
    /// Mapping from Unicode scalar value -> new dense subset GID.
    pub unicode_to_new_gid: BTreeMap<u32, u16>,
    /// Total number of glyphs in the subsetted font (`K`).
    pub glyph_count: u16,
    /// Font design units per em (`head.unitsPerEm`).
    pub units_per_em: u16,
    /// Deterministic 6-letter uppercase ASCII PDF subset tag (`A..=Z`).
    pub subset_tag: String,
    /// PostScript font name prefixed with `<TAG>+` (ISO 32000-1 §9.6.4).
    pub postscript_name: String,
    /// Typographic ascender in design units (`hhea.ascender`).
    pub ascender: i16,
    /// Typographic descender in design units (`hhea.descender`).
    pub descender: i16,
    /// Font bounding box `[xMin, yMin, xMax, yMax]` in design units (`head`).
    pub bbox: [i16; 4],
}

/// Subset a TrueType `.ttf` or `.ttc` face for the requested Unicode `codepoints`.
///
/// Always preserves `.notdef` at GID `0`, resolves composite glyph components via BFS
/// transitive closure, rewrites component GIDs inside `glyf`, and emits a valid 10-table
/// SFNT binary with sorted tags, 4-byte padding, per-table checksums, and `checkSumAdjustment`.
pub fn subset_ttf(
    font_bytes: &[u8],
    face_index: u32,
    codepoints: &[char],
) -> Result<SubsetResult, SubsetError> {
    subset_ttf_with_options(
        font_bytes,
        face_index,
        codepoints,
        &SubsetOptions::default(),
    )
}

/// Subset a TrueType `.ttf` or `.ttc` face with explicit [`SubsetOptions`].
pub fn subset_ttf_with_options(
    font_bytes: &[u8],
    face_index: u32,
    codepoints: &[char],
    options: &SubsetOptions,
) -> Result<SubsetResult, SubsetError> {
    let face = SfntFace::parse(font_bytes, face_index)?;
    let src_cmap = face.require_table(b"cmap", "cmap")?;

    let mut query_chars: Vec<char> = codepoints.to_vec();
    if options.retain_space {
        query_chars.push(' ');
    }
    let unicode_to_old_gid = resolve_codepoints_from_cmap(src_cmap, &query_chars);
    let seed_gids: Vec<u16> = unicode_to_old_gid.values().copied().collect();

    subset_parsed_face(&face, &seed_gids, &unicode_to_old_gid, options)
}

/// Subset a TrueType `.ttf` or `.ttc` face directly from shaped GIDs and an optional
/// `(unicode_scalar -> old_gid)` map (useful after OpenType `GSUB` shaping produces
/// ligature or vertical-form GIDs that are not directly in `cmap`).
pub fn subset_ttf_by_gids(
    font_bytes: &[u8],
    face_index: u32,
    seed_gids: &[u16],
    unicode_to_old_gid: &BTreeMap<u32, u16>,
    options: &SubsetOptions,
) -> Result<SubsetResult, SubsetError> {
    let face = SfntFace::parse(font_bytes, face_index)?;
    subset_parsed_face(&face, seed_gids, unicode_to_old_gid, options)
}

fn subset_parsed_face(
    face: &SfntFace<'_>,
    seed_gids: &[u16],
    unicode_to_old_gid: &BTreeMap<u32, u16>,
    options: &SubsetOptions,
) -> Result<SubsetResult, SubsetError> {
    match face.flavor {
        SfntFlavor::TrueType => {}
        SfntFlavor::OpenTypeCff => return Err(SubsetError::UnsupportedFlavor(0x4F54_544F)),
        SfntFlavor::Unknown(v) => return Err(SubsetError::UnsupportedFlavor(v)),
    }

    // Check OS/2.fsType embeddability when caller enforces strict license policy
    if !options.allow_restricted_license
        && let Some(os2) = face.table(b"OS/2")
        && let Some(fs_type) = read_u16_be(os2, 8)
        && (fs_type & 0x000F) == 0x0002
    {
        return Err(SubsetError::RestrictedLicense(fs_type));
    }

    let src_head = face.require_table(b"head", "head")?;
    let src_hhea = face.require_table(b"hhea", "hhea")?;
    let src_hmtx = face.require_table(b"hmtx", "hmtx")?;
    let src_maxp = face.require_table(b"maxp", "maxp")?;
    let src_loca = face.require_table(b"loca", "loca")?;
    let src_glyf = face.require_table(b"glyf", "glyf")?;

    let num_glyphs = read_u16_be(src_maxp, 4).ok_or(SubsetError::MalformedTable("maxp"))?;
    if num_glyphs == 0 {
        return Err(SubsetError::EmptyGlyphSet);
    }
    let src_index_to_loc_format =
        read_i16_be(src_head, 50).ok_or(SubsetError::MalformedTable("head"))?;

    let loca_offsets = LocaOffsets::parse(
        src_loca,
        num_glyphs,
        src_index_to_loc_format,
        src_glyf.len(),
    )?;

    // Step 1: BFS composite-glyph transitive closure & deterministic dense remapping
    let all_seeds = seed_gids
        .iter()
        .copied()
        .chain(unicode_to_old_gid.values().copied());
    let closure = compute_glyph_closure(all_seeds, num_glyphs, &loca_offsets, src_glyf)?;
    let glyph_count = closure.new_to_old.len() as u16;

    // Build unicode -> new_gid map
    let mut unicode_to_new_gid = BTreeMap::new();
    for (&cp, &old_gid) in unicode_to_old_gid {
        if let Some(&new_gid) = closure.old_to_new.get(&old_gid) {
            unicode_to_new_gid.insert(cp, new_gid);
        }
    }

    // Step 2: Rebuild glyf & loca (auto-selecting short vs long loca)
    let rebuilt_glyf =
        rebuild_glyf_and_loca(src_glyf, &loca_offsets, &closure, options.strip_hints)?;

    // Step 3: Rebuild remaining 8 SFNT tables
    let (head_bytes, units_per_em, bbox) =
        rebuild_head(src_head, rebuilt_glyf.index_to_loc_format)?;
    let rebuilt_hmtx = rebuild_hhea_and_hmtx(src_hhea, src_hmtx, &closure, &rebuilt_glyf.bboxes)?;
    let maxp_bytes = rebuild_maxp(src_maxp, glyph_count)?;
    let cmap_bytes = rebuild_cmap(&unicode_to_new_gid);
    let subset_tag = compute_subset_tag(face.raw_bytes, &closure.new_to_old);
    let (name_bytes, postscript_name) = rebuild_name(face.table(b"name"), &subset_tag);
    let os2_bytes = rebuild_os2(
        face.table(b"OS/2"),
        &unicode_to_new_gid,
        rebuilt_hmtx.ascender,
        rebuilt_hmtx.descender,
        units_per_em,
    );
    let post_bytes = rebuild_post(face.table(b"post"));

    // Step 4: Assemble exact 10-table SFNT binary in sorted tag order with checksums
    let mut out_tables: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
    out_tables.insert(*b"OS/2", os2_bytes);
    out_tables.insert(*b"cmap", cmap_bytes);
    out_tables.insert(*b"glyf", rebuilt_glyf.glyf);
    out_tables.insert(*b"head", head_bytes);
    out_tables.insert(*b"hhea", rebuilt_hmtx.hhea);
    out_tables.insert(*b"hmtx", rebuilt_hmtx.hmtx);
    out_tables.insert(*b"loca", rebuilt_glyf.loca);
    out_tables.insert(*b"maxp", maxp_bytes);
    out_tables.insert(*b"name", name_bytes);
    out_tables.insert(*b"post", post_bytes);

    let ttf_bytes = assemble_sfnt(&out_tables)?;

    Ok(SubsetResult {
        ttf_bytes,
        gid_map: closure.old_to_new,
        unicode_to_new_gid,
        glyph_count,
        units_per_em,
        subset_tag,
        postscript_name,
        ascender: rebuilt_hmtx.ascender,
        descender: rebuilt_hmtx.descender,
        bbox,
    })
}
