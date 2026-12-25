//! Advanced OpenType Shaping Extensions (Wave 17):
//! - [`var_font`]: OpenType Variable Fonts (`fvar`, `avar`, `HVAR`, `MVAR`)
//! - [`colr_cpal`]: OpenType Color Fonts (`CPAL` v0/v1, `COLR` v0 + v1 Paint DAG -> [`crate::paint::SceneLayerTree`])
//! - [`bitmap_strikes`]: Embedded color bitmap strikes (`sbix` & `CBLC`/`CBDT` Formats 17/18/19)
//! - [`script_itemizer`]: Unicode Script (`UScript`) + paired-bracket inheritance + UAX #51 Emoji presentation itemizer

pub mod bitmap_strikes;
pub mod colr_cpal;
pub mod script_itemizer;
pub mod var_font;

#[cfg(test)]
mod tests;

pub use bitmap_strikes::{
    BitmapFormat, BitmapGlyphMetrics, BitmapStrike, CbdtTable, CblcBitmapSize, CblcTable,
    ColorBitmapFont, DecodedRgbaBitmap, SbixStrikeInfo, SbixTable,
};
pub use colr_cpal::{
    ColrClipBox, ColrColorLine, ColrColorStop, ColrCompositeMode, ColrError, ColrPaint,
    ColrRenderOptions, ColrTable, ColrV0Layer, CpalTable, PaletteFlags,
};
pub use script_itemizer::{
    EmojiPresentation, ScriptRun, UScript, char_script, is_emoji_modifier,
    is_emoji_presentation_default, is_emoji_text_default, itemize_script_runs,
};
pub use var_font::{
    AXIS_ITAL, AXIS_OPSZ, AXIS_SLNT, AXIS_WDTH, AXIS_WGHT, AvarAxisMap, AvarSegmentMap, AvarTable,
    DeltaSetIndexMap, FvarAxis, FvarInstance, FvarTable, HvarTable, ItemVariationStore, MVAR_CPHT,
    MVAR_HASC, MVAR_HDSC, MVAR_HLGP, MVAR_STRO, MVAR_STRS, MVAR_UNDO, MVAR_UNDS, MVAR_VASC,
    MVAR_VDSC, MVAR_VLGP, MVAR_XHGT, MvarTable, RegionAxisCoordinates, VariableFontFace,
    VariableMetricsDelta,
};

use std::collections::BTreeMap;

/// Maximum SFNT table directory entries accepted when extracting tables from raw font bytes.
const MAX_SFNT_TABLES: usize = 128;

/// Zero-copy SFNT / TrueType Collection (`.ttf`, `.otf`, `.ttc`) table slice extractor.
pub fn extract_sfnt_tables(font_bytes: &[u8], face_index: u32) -> Option<BTreeMap<[u8; 4], &[u8]>> {
    if font_bytes.len() < 12 {
        return None;
    }
    let face_offset = if &font_bytes[0..4] == b"ttcf" {
        let num_fonts = read_u32(font_bytes, 8)?;
        if face_index >= num_fonts {
            return None;
        }
        let idx_off = 12usize.checked_add((face_index as usize).checked_mul(4)?)?;
        read_u32(font_bytes, idx_off)? as usize
    } else {
        if face_index != 0 {
            return None;
        }
        0usize
    };

    let num_tables = usize::from(read_u16(font_bytes, face_offset.checked_add(4)?)?);
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return None;
    }
    let records_start = face_offset.checked_add(12)?;
    let records_end = records_start.checked_add(num_tables.checked_mul(16)?)?;
    if records_end > font_bytes.len() {
        return None;
    }

    let mut map = BTreeMap::new();
    for i in 0..num_tables {
        let rec = records_start + i * 16;
        let tag = [
            font_bytes[rec],
            font_bytes[rec + 1],
            font_bytes[rec + 2],
            font_bytes[rec + 3],
        ];
        let off = read_u32(font_bytes, rec + 8)? as usize;
        let len = read_u32(font_bytes, rec + 12)? as usize;
        let end = off.checked_add(len)?;
        if end <= font_bytes.len() {
            map.insert(tag, &font_bytes[off..end]);
        }
    }
    Some(map)
}

#[inline]
pub(crate) fn read_u8(buf: &[u8], off: usize) -> Option<u8> {
    buf.get(off).copied()
}

#[inline]
pub(crate) fn read_i8(buf: &[u8], off: usize) -> Option<i8> {
    buf.get(off).map(|&b| b as i8)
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
pub(crate) fn read_u24(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(3)?)?;
    Some((u32::from(s[0]) << 16) | (u32::from(s[1]) << 8) | u32::from(s[2]))
}

#[inline]
pub(crate) fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
pub(crate) fn read_i32(buf: &[u8], off: usize) -> Option<i32> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
pub(crate) fn read_tag(buf: &[u8], off: usize) -> Option<[u8; 4]> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some([s[0], s[1], s[2], s[3]])
}

/// Read an OpenType `Fixed` (signed 16.16 fixed-point) number as `f64`.
#[inline]
pub(crate) fn read_fixed_16_16(buf: &[u8], off: usize) -> Option<f64> {
    read_i32(buf, off).map(|raw| f64::from(raw) / 65536.0)
}

/// Read an OpenType `F2DOT14` (signed 2.14 fixed-point) number as `f32`.
#[inline]
pub(crate) fn read_f2dot14(buf: &[u8], off: usize) -> Option<f32> {
    read_i16(buf, off).map(|raw| f32::from(raw) / 16384.0)
}
