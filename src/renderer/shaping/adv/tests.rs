//! Comprehensive unit tests for Wave 17 `renderer::shaping::adv`:
//! synthetic valid binary SFNT tables (`fvar`, `avar`, `HVAR`, `MVAR`, `CPAL` v0/v1,
//! `COLR` v0/v1 Paint DAG + cycle guard, `sbix`, `CBLC`/`CBDT` Formats 17/18/19)
//! and multi-script + UAX #24 paired-bracket + UAX #51 emoji itemization.

use super::*;
use crate::paint::{
    BlendMode, LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane, SpreadMode, VectorPath,
    validate_scene_tree,
};

// ============================================================================
// Synthetic Binary SFNT / OpenType Table Builders
// ============================================================================

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_u24(buf: &mut Vec<u8>, v: u32) {
    buf.push(((v >> 16) & 0xFF) as u8);
    buf.push(((v >> 8) & 0xFF) as u8);
    buf.push((v & 0xFF) as u8);
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_fixed(buf: &mut Vec<u8>, v: f64) {
    let raw = (v * 65536.0).round() as i32;
    buf.extend_from_slice(&raw.to_be_bytes());
}

fn push_f2dot14(buf: &mut Vec<u8>, v: f32) {
    let raw = (v * 16384.0).round() as i16;
    buf.extend_from_slice(&raw.to_be_bytes());
}

/// Assemble a valid minimal SFNT container from `(tag, payload)` table entries.
fn build_sfnt(tables: &[([u8; 4], &[u8])]) -> Vec<u8> {
    let mut sorted: Vec<([u8; 4], &[u8])> = tables.to_vec();
    sorted.sort_by_key(|(tag, _)| *tag);

    let num_tables = sorted.len() as u16;
    let mut out = Vec::new();
    // sfntVersion = 0x00010000 (TrueType)
    push_u32(&mut out, 0x0001_0000);
    push_u16(&mut out, num_tables);
    push_u16(&mut out, 16); // searchRange
    push_u16(&mut out, 0); // entrySelector
    push_u16(&mut out, 0); // rangeShift

    let header_len = 12 + sorted.len() * 16;
    let mut cur_off = header_len;
    let mut offsets = Vec::with_capacity(sorted.len());
    for (_, data) in &sorted {
        offsets.push(cur_off);
        let padded = (data.len() + 3) & !3;
        cur_off += padded;
    }

    for (i, (tag, data)) in sorted.iter().enumerate() {
        out.extend_from_slice(tag);
        push_u32(&mut out, 0); // checksum
        push_u32(&mut out, offsets[i] as u32);
        push_u32(&mut out, data.len() as u32);
    }

    for (_, data) in &sorted {
        out.extend_from_slice(data);
        let rem = out.len() & 3;
        if rem != 0 {
            out.resize(out.len() + (4 - rem), 0);
        }
    }
    out
}

/// Encode a minimal valid RGBA8 PNG image of size `(width, height)` filled with `rgba`.
fn build_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            pixels.extend_from_slice(&rgba);
        }
        writer.write_image_data(&pixels).expect("png data");
    }
    out
}

/// Build a synthetic `fvar` table with 2 axes (`wght` 100..400..900, `wdth` 75..100..125) and 2 instances.
fn build_fvar_table() -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // majorVersion
    push_u16(&mut b, 0); // minorVersion
    push_u16(&mut b, 16); // axesArrayOffset
    push_u16(&mut b, 2); // reserved
    push_u16(&mut b, 2); // axisCount
    push_u16(&mut b, 20); // axisSize
    push_u16(&mut b, 2); // instanceCount
    push_u16(&mut b, 14); // instanceSize (4 + 2*4 + 2 psNameID)

    // Axis 0: wght (100, 400, 900)
    b.extend_from_slice(&AXIS_WGHT);
    push_fixed(&mut b, 100.0);
    push_fixed(&mut b, 400.0);
    push_fixed(&mut b, 900.0);
    push_u16(&mut b, 0);
    push_u16(&mut b, 256);

    // Axis 1: wdth (75, 100, 125), hidden flag set
    b.extend_from_slice(&AXIS_WDTH);
    push_fixed(&mut b, 75.0);
    push_fixed(&mut b, 100.0);
    push_fixed(&mut b, 125.0);
    push_u16(&mut b, 0x0001);
    push_u16(&mut b, 257);

    // Instance 0: Regular (400, 100)
    push_u16(&mut b, 258);
    push_u16(&mut b, 0);
    push_fixed(&mut b, 400.0);
    push_fixed(&mut b, 100.0);
    push_u16(&mut b, 260);

    // Instance 1: Bold Condensed (700, 75)
    push_u16(&mut b, 259);
    push_u16(&mut b, 0);
    push_fixed(&mut b, 700.0);
    push_fixed(&mut b, 75.0);
    push_u16(&mut b, 261);

    b
}

/// Build a synthetic `avar` table for 2 axes: axis 0 remaps `0.5 -> 0.75`, axis 1 is identity.
fn build_avar_table() -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // major
    push_u16(&mut b, 0); // minor
    push_u16(&mut b, 0); // reserved
    push_u16(&mut b, 2); // axisCount

    // Axis 0 segment map: (-1,-1), (0,0), (0.5, 0.75), (1,1)
    push_u16(&mut b, 4);
    for (from, to) in [(-1.0, -1.0), (0.0, 0.0), (0.5, 0.75), (1.0, 1.0)] {
        push_f2dot14(&mut b, from);
        push_f2dot14(&mut b, to);
    }

    // Axis 1 segment map: empty (identity)
    push_u16(&mut b, 0);
    b
}

/// Build an `ItemVariationStore` for 2 axes and 2 regions:
/// - Region 0: axis0 = (0.0, 1.0, 1.0), axis1 = (0.0, 0.0, 0.0)  (Bold)
/// - Region 1: axis0 = (0.0, 0.0, 0.0), axis1 = (-1.0, -1.0, 0.0) (Condensed)
///
/// One `ItemVariationData` subtable with `deltas` rows (each `[delta_r0_i16, delta_r1_i8]`).
fn build_ivs_2axis(rows: &[(i16, i8)]) -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // format
    let region_list_off = 12u32; // header 8 + 1 * 4
    push_u32(&mut b, region_list_off);
    push_u16(&mut b, 1); // itemVariationDataCount
    // RegionList size = 4 + 2 regions * 2 axes * 6 = 28 bytes
    let ivd_off = region_list_off + 28;
    push_u32(&mut b, ivd_off);

    // VariationRegionList at offset 12
    push_u16(&mut b, 2); // axisCount
    push_u16(&mut b, 2); // regionCount
    // Region 0: axis0 (0, 1, 1), axis1 (0, 0, 0)
    push_f2dot14(&mut b, 0.0);
    push_f2dot14(&mut b, 1.0);
    push_f2dot14(&mut b, 1.0);
    push_f2dot14(&mut b, 0.0);
    push_f2dot14(&mut b, 0.0);
    push_f2dot14(&mut b, 0.0);
    // Region 1: axis0 (0, 0, 0), axis1 (-1, -1, 0)
    push_f2dot14(&mut b, 0.0);
    push_f2dot14(&mut b, 0.0);
    push_f2dot14(&mut b, 0.0);
    push_f2dot14(&mut b, -1.0);
    push_f2dot14(&mut b, -1.0);
    push_f2dot14(&mut b, 0.0);

    // ItemVariationData at offset 40
    push_u16(&mut b, rows.len() as u16); // itemCount
    push_u16(&mut b, 1); // wordDeltaCount: 1 i16 + 1 i8
    push_u16(&mut b, 2); // regionIndexCount
    push_u16(&mut b, 0); // regionIndexes[0]
    push_u16(&mut b, 1); // regionIndexes[1]
    for &(d0, d1) in rows {
        push_i16(&mut b, d0);
        b.push(d1 as u8);
    }
    b
}

fn build_hvar_table(rows: &[(i16, i8)], with_index_map: bool) -> Vec<u8> {
    let ivs = build_ivs_2axis(rows);
    let mut b = Vec::new();
    push_u16(&mut b, 1); // major
    push_u16(&mut b, 0); // minor
    let store_off = 20u32;
    push_u32(&mut b, store_off);
    let adv_map_off = if with_index_map {
        store_off + ivs.len() as u32
    } else {
        0
    };
    push_u32(&mut b, adv_map_off);
    push_u32(&mut b, 0); // lsbMap
    push_u32(&mut b, 0); // rsbMap
    b.extend_from_slice(&ivs);

    if with_index_map {
        // DeltaSetIndexMap Format 0: entryFormat = 0x07 (inner_bits=8, entry_size=1)
        // Map gid 0 -> (0, 0), gid 1 -> (0, 1), gid 2 -> (0, 0)
        b.push(0); // format 0
        b.push(0x07); // inner_bits = 8, entry_size = 1
        push_u16(&mut b, 3); // mapCount
        b.push(0);
        b.push(1);
        b.push(0);
    }
    b
}

fn build_mvar_table() -> Vec<u8> {
    // Tags MUST be sorted ascending in binary MVAR!
    // "hasc" < "hdsc" < "stro" < "undo"
    let ivs = build_ivs_2axis(&[
        (40, -10), // 0: hasc
        (-20, 0),  // 1: hdsc
        (16, 0),   // 2: stro
        (-12, 0),  // 3: undo
    ]);
    let mut b = Vec::new();
    push_u16(&mut b, 1); // major
    push_u16(&mut b, 0); // minor
    push_u16(&mut b, 0); // reserved
    push_u16(&mut b, 8); // valueRecordSize
    push_u16(&mut b, 4); // valueRecordCount
    let store_off = 12u16 + 4 * 8;
    push_u16(&mut b, store_off);

    for (idx, tag) in [MVAR_HASC, MVAR_HDSC, MVAR_STRO, MVAR_UNDO]
        .iter()
        .enumerate()
    {
        b.extend_from_slice(tag);
        push_u16(&mut b, 0); // outer
        push_u16(&mut b, idx as u16); // inner
    }
    b.extend_from_slice(&ivs);
    b
}

/// Build a `CPAL` v1 table with 2 palettes (Light & Dark), 3 entries each.
fn build_cpal_v1_table() -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 1); // version 1
    push_u16(&mut b, 3); // numPaletteEntries
    push_u16(&mut b, 2); // numPalettes
    push_u16(&mut b, 6); // numColorRecords
    // Header 12 + colorRecordIndices (2*2=4) + v1 offsets (12) = 28
    let color_records_off = 28u32;
    push_u32(&mut b, color_records_off);
    push_u16(&mut b, 0); // palette 0 starts at record 0
    push_u16(&mut b, 3); // palette 1 starts at record 3

    let palette_types_off = color_records_off + 6 * 4; // 52
    let palette_labels_off = palette_types_off + 2 * 4; // 60
    let entry_labels_off = palette_labels_off + 2 * 2; // 64
    push_u32(&mut b, palette_types_off);
    push_u32(&mut b, palette_labels_off);
    push_u32(&mut b, entry_labels_off);

    // 6 ColorRecords in BGRA byte order!
    // Palette 0: Red (255,0,0,255), Green (0,200,0,255), Blue (0,0,255,128)
    b.extend_from_slice(&[0, 0, 255, 255]);
    b.extend_from_slice(&[0, 200, 0, 255]);
    b.extend_from_slice(&[255, 0, 0, 128]);
    // Palette 1: Gold (255,215,0,255), White (255,255,255,255), Cyan (0,255,255,255)
    b.extend_from_slice(&[0, 215, 255, 255]);
    b.extend_from_slice(&[255, 255, 255, 255]);
    b.extend_from_slice(&[255, 255, 0, 255]);

    // Palette types (u32 each)
    push_u32(&mut b, PaletteFlags::USABLE_WITH_LIGHT_BACKGROUND);
    push_u32(&mut b, PaletteFlags::USABLE_WITH_DARK_BACKGROUND);
    // Palette label name IDs
    push_u16(&mut b, 300);
    push_u16(&mut b, 301);
    // Palette entry label name IDs
    push_u16(&mut b, 400);
    push_u16(&mut b, 401);
    push_u16(&mut b, 402);
    b
}

/// Build a `COLR` v0 table with glyph 10 composed of layer glyph 11 (palette 0) + layer glyph 12 (foreground 0xFFFF).
fn build_colr_v0_table() -> Vec<u8> {
    let mut b = Vec::new();
    push_u16(&mut b, 0); // version 0
    push_u16(&mut b, 1); // numBaseGlyphRecords
    push_u32(&mut b, 14); // baseGlyphRecordsOffset
    push_u32(&mut b, 20); // layerRecordsOffset
    push_u16(&mut b, 2); // numLayerRecords

    // BaseGlyphRecord: gid=10, firstLayer=0, numLayers=2
    push_u16(&mut b, 10);
    push_u16(&mut b, 0);
    push_u16(&mut b, 2);

    // LayerRecords
    push_u16(&mut b, 11);
    push_u16(&mut b, 0);
    push_u16(&mut b, 12);
    push_u16(&mut b, 0xFFFF);
    b
}

/// Build a rich `COLR` v1 table with:
/// - Glyph 20: `PaintColrLayers` (3 layers: LinearGradient glyph 21, RadialGradient glyph 22, SweepGradient glyph 23)
/// - Glyph 30: `PaintTransform` -> `PaintComposite(Multiply)` of two `PaintGlyph(PaintSolid)` layers + `ClipBox`
/// - Glyph 40: Cyclic self-referential `PaintColrGlyph(40)` for cycle guard verification
fn build_colr_v1_table() -> Vec<u8> {
    let mut b = vec![0u8; 34]; // v1 header placeholder

    // --- BaseGlyphList ---
    let bgl_off = b.len();
    push_u32(&mut b, 3); // 3 base glyphs: 20, 30, 40
    let bgl_rec20_off_pos = b.len() + 2;
    push_u16(&mut b, 20);
    push_u32(&mut b, 0); // patch later
    let bgl_rec30_off_pos = b.len() + 2;
    push_u16(&mut b, 30);
    push_u32(&mut b, 0); // patch later
    let bgl_rec40_off_pos = b.len() + 2;
    push_u16(&mut b, 40);
    push_u32(&mut b, 0); // patch later

    // --- LayerList (3 layers for glyph 20) ---
    let ll_off = b.len();
    push_u32(&mut b, 3);
    let ll_p0_pos = b.len();
    push_u32(&mut b, 0);
    let ll_p1_pos = b.len();
    push_u32(&mut b, 0);
    let ll_p2_pos = b.len();
    push_u32(&mut b, 0);

    // Paint for glyph 20: PaintColrLayers (format 1, numLayers=3, firstLayerIndex=0)
    let p20_off = b.len();
    b.push(1);
    b.push(3);
    push_u32(&mut b, 0);

    // Layer 0: PaintGlyph(gid=21) -> PaintLinearGradient
    let l0_off = b.len();
    b.push(10); // PaintGlyph
    push_u24(&mut b, 6); // child right after PaintGlyph (6 bytes)
    push_u16(&mut b, 21);
    // PaintLinearGradient (16 bytes)
    b.push(4);
    push_u24(&mut b, 16); // ColorLine right after (16 bytes)
    push_i16(&mut b, 0); // x0
    push_i16(&mut b, 0); // y0
    push_i16(&mut b, 500); // x1
    push_i16(&mut b, 0); // y1
    push_i16(&mut b, 0); // x2
    push_i16(&mut b, 500); // y2
    // ColorLine (Pad, 2 stops)
    b.push(0); // Pad
    push_u16(&mut b, 2);
    push_f2dot14(&mut b, 0.0);
    push_u16(&mut b, 0);
    push_f2dot14(&mut b, 1.0);
    push_f2dot14(&mut b, 1.0);
    push_u16(&mut b, 1);
    push_f2dot14(&mut b, 1.0);

    // Layer 1: PaintGlyph(gid=22) -> PaintRadialGradient
    let l1_off = b.len();
    b.push(10);
    push_u24(&mut b, 6);
    push_u16(&mut b, 22);
    // PaintRadialGradient (16 bytes)
    b.push(6);
    push_u24(&mut b, 16);
    push_i16(&mut b, 100); // x0
    push_i16(&mut b, 100); // y0
    push_u16(&mut b, 20); // r0
    push_i16(&mut b, 100); // x1
    push_i16(&mut b, 100); // y1
    push_u16(&mut b, 200); // r1
    // ColorLine (Reflect, 2 stops)
    b.push(2); // Reflect
    push_u16(&mut b, 2);
    push_f2dot14(&mut b, 0.0);
    push_u16(&mut b, 1);
    push_f2dot14(&mut b, 1.0);
    push_f2dot14(&mut b, 1.0);
    push_u16(&mut b, 2);
    push_f2dot14(&mut b, 0.5);

    // Layer 2: PaintGlyph(gid=23) -> PaintSweepGradient
    let l2_off = b.len();
    b.push(10);
    push_u24(&mut b, 6);
    push_u16(&mut b, 23);
    // PaintSweepGradient (12 bytes)
    b.push(8);
    push_u24(&mut b, 12);
    push_i16(&mut b, 250); // cx
    push_i16(&mut b, 250); // cy
    push_f2dot14(&mut b, 0.0); // start 0 deg
    push_f2dot14(&mut b, 1.0); // end 180 deg
    // ColorLine (Repeat, 2 stops)
    b.push(1);
    push_u16(&mut b, 2);
    push_f2dot14(&mut b, 0.0);
    push_u16(&mut b, 0);
    push_f2dot14(&mut b, 1.0);
    push_f2dot14(&mut b, 1.0);
    push_u16(&mut b, 2);
    push_f2dot14(&mut b, 1.0);

    // Paint for glyph 30: PaintTransform(scale 2x, tx=10, ty=20) -> PaintComposite(Multiply)
    let p30_off = b.len();
    b.push(12); // PaintTransform (7 bytes)
    push_u24(&mut b, 7 + 24); // child PaintComposite after 24-byte Affine2x3
    push_u24(&mut b, 7); // Affine2x3 right after PaintTransform
    // Affine2x3: xx=2, yx=0, xy=0, yy=2, dx=10, dy=20
    push_fixed(&mut b, 2.0);
    push_fixed(&mut b, 0.0);
    push_fixed(&mut b, 0.0);
    push_fixed(&mut b, 2.0);
    push_fixed(&mut b, 10.0);
    push_fixed(&mut b, 20.0);

    // PaintComposite (8 bytes): src = +8, mode = 23 (Multiply), dst = +19
    b.push(32);
    push_u24(&mut b, 8); // source PaintGlyph(31) -> PaintSolid(0)
    b.push(23); // Multiply
    push_u24(&mut b, 8 + 11); // backdrop PaintGlyph(32) -> PaintSolid(1)

    // Source (11 bytes): PaintGlyph(6) + PaintSolid(5)
    b.push(10);
    push_u24(&mut b, 6);
    push_u16(&mut b, 31);
    b.push(2);
    push_u16(&mut b, 0);
    push_f2dot14(&mut b, 1.0);

    // Backdrop (11 bytes): PaintGlyph(6) + PaintSolid(5)
    b.push(10);
    push_u24(&mut b, 6);
    push_u16(&mut b, 32);
    b.push(2);
    push_u16(&mut b, 1);
    push_f2dot14(&mut b, 1.0);

    // Paint for glyph 40: Cyclic PaintColrGlyph(40)
    let p40_off = b.len();
    b.push(11);
    push_u16(&mut b, 40);

    // --- ClipList (ClipBox for glyph 30: [0, 0, 600, 700]) ---
    let cl_off = b.len();
    b.push(1); // format 1
    push_u32(&mut b, 1); // numClips = 1
    push_u16(&mut b, 30); // startGlyphID
    push_u16(&mut b, 30); // endGlyphID
    push_u24(&mut b, 5 + 7); // clipBoxOffset from ClipList
    // ClipBox Format 1
    b.push(1);
    push_i16(&mut b, 0);
    push_i16(&mut b, 0);
    push_i16(&mut b, 600);
    push_i16(&mut b, 700);

    // Patch BaseGlyphList relative offsets
    let write_u32_at = |buf: &mut [u8], pos: usize, val: u32| {
        buf[pos..pos + 4].copy_from_slice(&val.to_be_bytes());
    };
    write_u32_at(&mut b, bgl_rec20_off_pos, (p20_off - bgl_off) as u32);
    write_u32_at(&mut b, bgl_rec30_off_pos, (p30_off - bgl_off) as u32);
    write_u32_at(&mut b, bgl_rec40_off_pos, (p40_off - bgl_off) as u32);

    // Patch LayerList relative offsets
    write_u32_at(&mut b, ll_p0_pos, (l0_off - ll_off) as u32);
    write_u32_at(&mut b, ll_p1_pos, (l1_off - ll_off) as u32);
    write_u32_at(&mut b, ll_p2_pos, (l2_off - ll_off) as u32);

    // Patch COLR v1 header
    b[0..2].copy_from_slice(&1u16.to_be_bytes()); // version 1
    write_u32_at(&mut b, 14, bgl_off as u32);
    write_u32_at(&mut b, 18, ll_off as u32);
    write_u32_at(&mut b, 22, cl_off as u32);

    b
}

/// Build an `sbix` table with 2 strikes (ppem=32 and ppem=64) for `num_glyphs = 4`:
/// - gid 1: PNG strike
/// - gid 2: `dupe` -> gid 1
/// - gid 3: cyclic `dupe` -> gid 3
fn build_sbix_table(png32: &[u8], png64: &[u8]) -> Vec<u8> {
    let build_strike = |ppem: u16, png_bytes: &[u8]| -> Vec<u8> {
        let mut s = Vec::new();
        push_u16(&mut s, ppem);
        push_u16(&mut s, 72); // ppi
        // glyphDataOffsets for 4 glyphs -> 5 u32 entries (20 bytes), data starts at 24
        let off0 = 24u32; // gid 0 empty
        let off1 = off0;
        let g1_len = 8 + png_bytes.len() as u32;
        let off2 = off1 + g1_len;
        let g2_len = 8 + 2; // dupe -> gid 1
        let off3 = off2 + g2_len;
        let g3_len = 8 + 2; // dupe -> gid 3 (cycle)
        let off4 = off3 + g3_len;

        for o in [off0, off1, off2, off3, off4] {
            push_u32(&mut s, o);
        }
        // gid 1: PNG
        push_i16(&mut s, 2); // originOffsetX
        push_i16(&mut s, -4); // originOffsetY
        s.extend_from_slice(b"png ");
        s.extend_from_slice(png_bytes);
        // gid 2: dupe -> gid 1
        push_i16(&mut s, 0);
        push_i16(&mut s, 0);
        s.extend_from_slice(b"dupe");
        push_u16(&mut s, 1);
        // gid 3: cyclic dupe -> gid 3
        push_i16(&mut s, 0);
        push_i16(&mut s, 0);
        s.extend_from_slice(b"dupe");
        push_u16(&mut s, 3);
        s
    };

    let s32 = build_strike(32, png32);
    let s64 = build_strike(64, png64);

    let mut b = Vec::new();
    push_u16(&mut b, 1); // version 1
    push_u16(&mut b, 1); // flags
    push_u32(&mut b, 2); // numStrikes
    let off32 = 16u32;
    let off64 = off32 + s32.len() as u32;
    push_u32(&mut b, off32);
    push_u32(&mut b, off64);
    b.extend_from_slice(&s32);
    b.extend_from_slice(&s64);
    b
}

/// Build a synthetic `CBLC` + `CBDT` pair covering Format 17 (gid 5), Format 18 (gid 6), and Format 19 (gid 7).
fn build_cblc_cbdt_tables(png_f17: &[u8], png_f18: &[u8], png_f19: &[u8]) -> (Vec<u8>, Vec<u8>) {
    // --- CBDT ---
    let mut cbdt = Vec::new();
    push_u16(&mut cbdt, 3); // major
    push_u16(&mut cbdt, 0); // minor

    // Format 17 entry for gid 5
    let f17_off = cbdt.len() as u32;
    cbdt.push(4); // height
    cbdt.push(4); // width
    cbdt.push(1); // bearingX
    cbdt.push(4); // bearingY
    cbdt.push(5); // advance
    push_u32(&mut cbdt, png_f17.len() as u32);
    cbdt.extend_from_slice(png_f17);
    let f17_len = cbdt.len() as u32 - f17_off;

    // Format 18 entry for gid 6
    let f18_off = cbdt.len() as u32;
    cbdt.push(6); // height
    cbdt.push(6); // width
    cbdt.push(0); // horiBearingX
    cbdt.push(6); // horiBearingY
    cbdt.push(7); // horiAdvance
    cbdt.push(0); // vertBearingX
    cbdt.push(0); // vertBearingY
    cbdt.push(7); // vertAdvance
    push_u32(&mut cbdt, png_f18.len() as u32);
    cbdt.extend_from_slice(png_f18);
    let f18_len = cbdt.len() as u32 - f18_off;

    // Format 19 entry for gid 7 (PNG only; metrics in CBLC IndexSubTable Format 2)
    let f19_off = cbdt.len() as u32;
    push_u32(&mut cbdt, png_f19.len() as u32);
    cbdt.extend_from_slice(png_f19);
    let f19_len = cbdt.len() as u32 - f19_off;

    // --- CBLC ---
    let mut cblc = Vec::new();
    push_u16(&mut cblc, 3); // major
    push_u16(&mut cblc, 0); // minor
    push_u32(&mut cblc, 1); // numSizes = 1

    let array_off = 8u32 + 48; // 56
    // Build 3 IndexSubTableArray entries (24 bytes) + 3 subtables
    let sub1_add = 24u32;
    // Subtable 1 (IndexFormat 1, ImageFormat 17): header 8 + 2*4 offsets = 16 bytes
    let sub2_add = sub1_add + 16;
    // Subtable 2 (IndexFormat 3, ImageFormat 18): header 8 + 2*2 offsets = 12 bytes
    let sub3_add = sub2_add + 12;
    // Subtable 3 (IndexFormat 2, ImageFormat 19): header 8 + imageSize(4) + BigGlyphMetrics(8) = 20 bytes
    let index_tables_size = sub3_add + 20;

    // BitmapSize record (48 bytes)
    push_u32(&mut cblc, array_off);
    push_u32(&mut cblc, index_tables_size);
    push_u32(&mut cblc, 3); // numberOfIndexSubTables
    push_u32(&mut cblc, 0); // colorRef
    cblc.extend_from_slice(&[0u8; 24]); // hori + vert SbitLineMetrics
    push_u16(&mut cblc, 5); // startGlyphIndex
    push_u16(&mut cblc, 7); // endGlyphIndex
    cblc.push(109); // ppemX
    cblc.push(109); // ppemY
    cblc.push(32); // bitDepth
    cblc.push(1); // flags

    // IndexSubTableArray (3 * 8 bytes)
    push_u16(&mut cblc, 5);
    push_u16(&mut cblc, 5);
    push_u32(&mut cblc, sub1_add);

    push_u16(&mut cblc, 6);
    push_u16(&mut cblc, 6);
    push_u32(&mut cblc, sub2_add);

    push_u16(&mut cblc, 7);
    push_u16(&mut cblc, 7);
    push_u32(&mut cblc, sub3_add);

    // Subtable 1: IndexFormat 1, ImageFormat 17
    push_u16(&mut cblc, 1);
    push_u16(&mut cblc, 17);
    push_u32(&mut cblc, f17_off);
    push_u32(&mut cblc, 0);
    push_u32(&mut cblc, f17_len);

    // Subtable 2: IndexFormat 3, ImageFormat 18
    push_u16(&mut cblc, 3);
    push_u16(&mut cblc, 18);
    push_u32(&mut cblc, f18_off);
    push_u16(&mut cblc, 0);
    push_u16(&mut cblc, f18_len as u16);

    // Subtable 3: IndexFormat 2, ImageFormat 19
    push_u16(&mut cblc, 2);
    push_u16(&mut cblc, 19);
    push_u32(&mut cblc, f19_off);
    push_u32(&mut cblc, f19_len);
    // BigGlyphMetrics (8 bytes)
    cblc.push(8); // height
    cblc.push(8); // width
    cblc.push(2); // horiBearingX
    cblc.push(8); // horiBearingY
    cblc.push(10); // horiAdvance
    cblc.push(0);
    cblc.push(0);
    cblc.push(10);

    (cblc, cbdt)
}

// ============================================================================
// Tests (16 thorough test cases)
// ============================================================================

#[test]
fn test_fvar_axes_instances_and_normalization() {
    let fvar_bytes = build_fvar_table();
    let fvar = FvarTable::parse(&fvar_bytes).expect("parse fvar");

    assert_eq!(fvar.axes.len(), 2);
    assert_eq!(fvar.axes[0].tag, AXIS_WGHT);
    assert!(!fvar.axes[0].is_hidden());
    assert_eq!(fvar.axes[1].tag, AXIS_WDTH);
    assert!(fvar.axes[1].is_hidden());

    // Weight 400 -> 0.0, 900 -> 1.0, 100 -> -1.0, 650 -> 0.5, clamped above max
    assert!((fvar.axes[0].normalize(400.0) - 0.0).abs() < 1e-6);
    assert!((fvar.axes[0].normalize(900.0) - 1.0).abs() < 1e-6);
    assert!((fvar.axes[0].normalize(100.0) - (-1.0)).abs() < 1e-6);
    assert!((fvar.axes[0].normalize(650.0) - 0.5).abs() < 1e-6);
    assert!((fvar.axes[0].normalize(1500.0) - 1.0).abs() < 1e-6);

    // Named instance 1: Bold Condensed (700, 75) -> (0.6, -1.0)
    assert_eq!(fvar.instances.len(), 2);
    assert_eq!(fvar.instances[1].postscript_name_id, Some(261));
    let inst1 = fvar.normalize_instance(1).expect("instance 1");
    assert!((inst1[0] - 0.6).abs() < 1e-5);
    assert!((inst1[1] - (-1.0)).abs() < 1e-5);
}

#[test]
fn test_avar_piecewise_linear_segment_mapping() {
    let avar_bytes = build_avar_table();
    let avar = AvarTable::parse(&avar_bytes).expect("parse avar");
    assert_eq!(avar.segments.len(), 2);

    // Axis 0 maps (0.0 -> 0.0), (0.5 -> 0.75), (1.0 -> 1.0)
    assert!((avar.segments[0].map(0.25) - 0.375).abs() < 1e-4);
    assert!((avar.segments[0].map(0.5) - 0.75).abs() < 1e-4);
    assert!((avar.segments[0].map(0.75) - 0.875).abs() < 1e-4);
    // Axis 1 is empty -> identity
    assert!((avar.segments[1].map(-0.4) - (-0.4)).abs() < 1e-6);
}

#[test]
fn test_hvar_direct_and_delta_set_index_map() {
    // Glyph 0: +100 on Bold, -30 on Condensed; Glyph 1: +200 on Bold, -50 on Condensed
    let hvar_direct_bytes = build_hvar_table(&[(100, -30), (200, -50)], false);
    let hvar_direct = HvarTable::parse(&hvar_direct_bytes).expect("parse direct HVAR");

    // Default coords (0, 0) -> 0 delta
    assert_eq!(hvar_direct.advance_width_delta_i32(1, &[0.0, 0.0]), 0);
    // Half bold (0.5, 0.0) -> +100
    assert_eq!(hvar_direct.advance_width_delta_i32(1, &[0.5, 0.0]), 100);
    // Full bold + full condensed (1.0, -1.0) -> 200 - 50 = 150
    assert_eq!(hvar_direct.advance_width_delta_i32(1, &[1.0, -1.0]), 150);

    // With DeltaSetIndexMap: gid 2 maps to inner=0 (+100, -30)
    let hvar_mapped_bytes = build_hvar_table(&[(100, -30), (200, -50)], true);
    let hvar_mapped = HvarTable::parse(&hvar_mapped_bytes).expect("parse mapped HVAR");
    assert_eq!(hvar_mapped.advance_width_delta_i32(2, &[1.0, -1.0]), 70);
    // Out-of-bounds gid clamps to last map entry (gid 2 -> inner 0)
    assert_eq!(hvar_mapped.advance_width_delta_i32(99, &[1.0, 0.0]), 100);
}

#[test]
fn test_mvar_and_sfnt_variable_font_face() {
    let fvar = build_fvar_table();
    let avar = build_avar_table();
    let hvar = build_hvar_table(&[(80, -20), (120, -40)], false);
    let mvar = build_mvar_table();

    let sfnt = build_sfnt(&[
        (*b"fvar", &fvar),
        (*b"avar", &avar),
        (*b"HVAR", &hvar),
        (*b"MVAR", &mvar),
    ]);

    let vf = VariableFontFace::parse_sfnt(&sfnt, 0).expect("parse VariableFontFace");
    // wght=650 -> fvar 0.5 -> avar 0.75; wdth=75 -> -1.0
    let coords = vf.normalize_user_coords(&[(AXIS_WGHT, 650.0), (AXIS_WDTH, 75.0)]);
    assert!((coords[0] - 0.75).abs() < 1e-4);
    assert!((coords[1] - (-1.0)).abs() < 1e-4);

    // gid 1 advance: base 500 + (0.75 * 120 + 1.0 * -40) = 500 + 50 = 550
    assert_eq!(vf.variable_advance_width(500, 1, &coords), 550);

    // MVAR deltas at (0.75, -1.0):
    // hasc = 0.75*40 + 1.0*(-10) = 20.0
    // hdsc = 0.75*(-20) = -15.0
    // stro = 0.75*16 = 12.0
    // undo = 0.75*(-12) = -9.0
    let metrics = vf.variable_metrics(&coords);
    assert!((metrics.ascender - 20.0).abs() < 1e-3);
    assert!((metrics.descender - (-15.0)).abs() < 1e-3);
    assert!((metrics.strikeout_offset - 12.0).abs() < 1e-3);
    assert!((metrics.underline_offset - (-9.0)).abs() < 1e-3);
}

#[test]
fn test_cpal_v1_palettes_bgra_and_foreground() {
    let cpal_bytes = build_cpal_v1_table();
    let cpal = CpalTable::parse(&cpal_bytes).expect("parse CPAL v1");

    assert_eq!(cpal.version(), 1);
    assert_eq!(cpal.num_palettes(), 2);
    assert_eq!(cpal.num_palette_entries(), 3);

    // Palette 0 entry 0: Red (BGRA [0,0,255,255])
    assert_eq!(
        cpal.color(0, 0, PaintColor::BLACK),
        Some(PaintColor::rgba(255, 0, 0, 255))
    );
    // Palette 0 entry 2: Semi-transparent Blue
    assert_eq!(
        cpal.color(0, 2, PaintColor::BLACK),
        Some(PaintColor::rgba(0, 0, 255, 128))
    );
    // Palette 1 entry 0: Gold
    assert_eq!(
        cpal.color(1, 0, PaintColor::BLACK),
        Some(PaintColor::rgba(255, 215, 0, 255))
    );
    // Foreground sentinel 0xFFFF
    let fg = PaintColor::rgb(12, 34, 56);
    assert_eq!(cpal.color(0, 0xFFFF, fg), Some(fg));

    // v1 palette usability flags & name IDs
    assert!(cpal.palette_flags(0).unwrap().usable_with_light_bg());
    assert!(cpal.palette_flags(1).unwrap().usable_with_dark_bg());
    assert_eq!(cpal.palette_label_name_id(1), Some(301));
    assert_eq!(cpal.palette_entry_label_name_id(2), Some(402));
}

#[test]
fn test_colr_v0_layers_and_scene_tree_emission() {
    let cpal_bytes = build_cpal_v1_table();
    let colr_bytes = build_colr_v0_table();
    let sfnt = build_sfnt(&[(*b"CPAL", &cpal_bytes), (*b"COLR", &colr_bytes)]);

    let (colr, cpal) = ColrTable::parse_sfnt(&sfnt, 0).expect("parse SFNT COLR/CPAL");
    assert_eq!(colr.version(), 0);

    let layers = colr.v0_layers(10).expect("gid 10 layers");
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].glyph_id, 11);
    assert_eq!(layers[1].palette_index, 0xFFFF);

    let opts = ColrRenderOptions {
        foreground: PaintColor::rgb(10, 20, 30),
        ..ColrRenderOptions::default()
    };
    let tree = colr
        .render_glyph_to_scene_tree(&cpal, 10, &opts, |gid| {
            Some(VectorPath::from_rect(f64::from(gid), 0.0, 200.0, 200.0))
        })
        .expect("render COLR v0");

    assert!(validate_scene_tree(&tree, None).is_valid());
    let flat = tree.flatten_to_commands();
    let fill_paths: Vec<&PaintBrush> = flat
        .iter()
        .filter_map(|c| match c {
            PaintCommand::FillPath { brush, .. } => Some(brush),
            _ => None,
        })
        .collect();
    assert_eq!(fill_paths.len(), 2);
    assert_eq!(
        *fill_paths[0],
        PaintBrush::Solid(PaintColor::rgba(255, 0, 0, 255))
    );
    assert_eq!(
        *fill_paths[1],
        PaintBrush::Solid(PaintColor::rgb(10, 20, 30))
    );
}

#[test]
fn test_colr_v1_gradients_to_scene_layer_tree() {
    let cpal_bytes = build_cpal_v1_table();
    let colr_bytes = build_colr_v1_table();
    let cpal = CpalTable::parse(&cpal_bytes).expect("cpal");
    let colr = ColrTable::parse(&colr_bytes).expect("colr v1");
    assert_eq!(colr.version(), 1);

    let paint = colr.v1_paint(20).expect("decode gid 20");
    match &paint {
        ColrPaint::ColrLayers { layers } => assert_eq!(layers.len(), 3),
        other => panic!("expected ColrLayers, got {other:?}"),
    }

    let opts = ColrRenderOptions::default();
    let tree = colr
        .render_glyph_to_scene_tree(&cpal, 20, &opts, |_| {
            Some(VectorPath::from_rect(0.0, 0.0, 500.0, 500.0))
        })
        .expect("render COLR v1 gradients");

    assert!(validate_scene_tree(&tree, None).is_valid());
    let flat = tree.flatten_to_commands();
    let mut saw_linear = false;
    let mut saw_radial = false;
    let mut saw_sweep = false;
    for cmd in &flat {
        if let PaintCommand::FillPath { brush, .. } = cmd {
            match brush {
                PaintBrush::LinearGradient { stops, spread, .. } => {
                    assert_eq!(stops.len(), 2);
                    assert_eq!(*spread, SpreadMode::Pad);
                    saw_linear = true;
                }
                PaintBrush::RadialGradient { stops, spread, .. } => {
                    assert_eq!(stops.len(), 2);
                    assert_eq!(*spread, SpreadMode::Reflect);
                    saw_radial = true;
                }
                PaintBrush::ConicalGradient { stops, .. } => {
                    assert_eq!(stops.len(), 2);
                    saw_sweep = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_linear && saw_radial && saw_sweep);
}

#[test]
fn test_colr_v1_transform_composite_and_clip_box() {
    let cpal_bytes = build_cpal_v1_table();
    let colr_bytes = build_colr_v1_table();
    let cpal = CpalTable::parse(&cpal_bytes).expect("cpal");
    let colr = ColrTable::parse(&colr_bytes).expect("colr v1");

    let cb = colr.v1_clip_box(30).expect("clip box for gid 30");
    assert_eq!(cb.x_max, 600.0);
    assert_eq!(cb.y_max, 700.0);

    let opts = ColrRenderOptions::default();
    let tree = colr
        .render_glyph_to_scene_tree(&cpal, 30, &opts, |_| {
            Some(VectorPath::from_rect(0.0, 0.0, 300.0, 300.0))
        })
        .expect("render COLR v1 composite");

    assert!(validate_scene_tree(&tree, None).is_valid());
    // Verify FlowContent root carries ClipBox + Transform + IsolationGroup + Multiply blend mode.
    let flow = tree.plane(PaintPlane::FlowContent).expect("flow plane");
    assert_eq!(flow.nodes.len(), 1);
    match &flow.nodes[0] {
        LayerNode::Group { clip, children, .. } => {
            assert!(clip.is_some());
            assert!(matches!(children[0], LayerNode::Transform { .. }));
        }
        other => panic!("expected root Group, got {other:?}"),
    }

    let flat = tree.flatten_to_commands();
    let has_multiply = flat.iter().any(|cmd| {
        matches!(
            cmd,
            PaintCommand::PushOpacity {
                blend_mode: BlendMode::Multiply,
                ..
            }
        )
    });
    assert!(
        has_multiply,
        "expected Multiply blend mode from PaintComposite"
    );
}

#[test]
fn test_colr_v1_cycle_guard_rejects_self_loop() {
    let colr_bytes = build_colr_v1_table();
    let colr = ColrTable::parse(&colr_bytes).expect("colr v1");
    let err = colr
        .v1_paint(40)
        .expect_err("self-referential glyph 40 must trigger CycleDetected");
    assert!(matches!(err, ColrError::CycleDetected { .. }));
}

#[test]
fn test_sbix_ppem_selection_dupe_and_png_rgba_decode() {
    let png32 = build_solid_png(2, 2, [255, 0, 0, 255]);
    let png64 = build_solid_png(4, 4, [0, 128, 255, 255]);
    let sbix_bytes = build_sbix_table(&png32, &png64);
    // Minimal maxp table with numGlyphs = 4
    let mut maxp = Vec::new();
    push_u32(&mut maxp, 0x0001_0000);
    push_u16(&mut maxp, 4);

    let sfnt = build_sfnt(&[(*b"maxp", &maxp), (*b"sbix", &sbix_bytes)]);
    let bmp_font = ColorBitmapFont::parse_sfnt(&sfnt, 0).expect("parse sbix SFNT");

    // Request 48 ppem -> selects smallest strike >= 48, which is 64 ppem!
    let s64 = bmp_font.glyph_bitmap(1, 48).expect("gid 1 @ 48ppem");
    assert_eq!(s64.ppem_x, 64);
    assert_eq!(s64.format, BitmapFormat::Png);
    assert_eq!(s64.metrics.origin_offset_x, 2);
    assert_eq!(s64.metrics.origin_offset_y, -4);
    let rgba = s64.decode_rgba().expect("decode PNG -> RGBA");
    assert_eq!(rgba.width, 4);
    assert_eq!(rgba.height, 4);
    assert_eq!(&rgba.rgba[0..4], &[0, 128, 255, 255]);

    // Request exact 32 ppem -> selects 32 ppem
    let s32 = bmp_font.glyph_bitmap(1, 32).expect("gid 1 @ 32ppem");
    assert_eq!(s32.ppem_x, 32);
    assert_eq!(s32.decode_rgba().unwrap().width, 2);

    // gid 2 is `dupe` -> resolves to gid 1
    let dupe = bmp_font.glyph_bitmap(2, 32).expect("gid 2 dupe");
    assert_eq!(&dupe.decode_rgba().unwrap().rgba[0..4], &[255, 0, 0, 255]);

    // gid 3 is cyclic `dupe` -> cleanly returns None without looping
    assert!(bmp_font.glyph_bitmap(3, 32).is_none());
}

#[test]
fn test_cblc_cbdt_formats_17_18_19_png_extraction() {
    let png17 = build_solid_png(4, 4, [10, 200, 30, 255]);
    let png18 = build_solid_png(6, 6, [200, 10, 150, 255]);
    let png19 = build_solid_png(8, 8, [50, 100, 240, 200]);

    let (cblc_bytes, cbdt_bytes) = build_cblc_cbdt_tables(&png17, &png18, &png19);
    let sfnt = build_sfnt(&[(*b"CBLC", &cblc_bytes), (*b"CBDT", &cbdt_bytes)]);

    let font = ColorBitmapFont::parse_sfnt(&sfnt, 0).expect("parse CBLC/CBDT SFNT");

    // Format 17 (gid 5)
    let g5 = font.glyph_bitmap(5, 109).expect("gid 5 Format 17");
    assert_eq!(g5.metrics.width, 4);
    assert_eq!(g5.metrics.advance, 5);
    let r5 = g5.decode_rgba().expect("decode Format 17 PNG");
    assert_eq!((r5.width, r5.height), (4, 4));
    assert_eq!(&r5.rgba[0..4], &[10, 200, 30, 255]);

    // Format 18 (gid 6)
    let g6 = font.glyph_bitmap(6, 109).expect("gid 6 Format 18");
    assert_eq!(g6.metrics.width, 6);
    assert_eq!(g6.metrics.advance, 7);
    let r6 = g6.decode_rgba().expect("decode Format 18 PNG");
    assert_eq!((r6.width, r6.height), (6, 6));
    assert_eq!(&r6.rgba[0..4], &[200, 10, 150, 255]);

    // Format 19 (gid 7, metrics inherited from CBLC IndexSubTable Format 2)
    let g7 = font.glyph_bitmap(7, 109).expect("gid 7 Format 19");
    assert_eq!(g7.metrics.width, 8);
    assert_eq!(g7.metrics.advance, 10);
    let r7 = g7.decode_rgba().expect("decode Format 19 PNG");
    assert_eq!((r7.width, r7.height), (8, 8));
    assert_eq!(&r7.rgba[0..4], &[50, 100, 240, 200]);
}

#[test]
fn test_script_itemizer_multilingual_coverage() {
    let text = "Hello 한글 漢字 ひらがな カタカナ Ελληνικά Кириллица العربية עברית हिन्दी ไทย";
    let runs = itemize_script_runs(text);

    let scripts: Vec<UScript> = runs.iter().map(|r| r.script).collect();
    assert_eq!(
        scripts,
        vec![
            UScript::Latin,
            UScript::Hangul,
            UScript::Han,
            UScript::Hiragana,
            UScript::Katakana,
            UScript::Greek,
            UScript::Cyrillic,
            UScript::Arabic,
            UScript::Hebrew,
            UScript::Devanagari,
            UScript::Thai,
        ]
    );

    assert!(UScript::Arabic.is_rtl());
    assert!(UScript::Hebrew.is_rtl());
    assert!(!UScript::Hangul.is_rtl());
    assert_eq!(UScript::Hangul.opentype_tag(), *b"hang");
    assert_eq!(UScript::Devanagari.opentype_tag(), *b"deva");
    assert_eq!(UScript::Thai.opentype_tag(), *b"thai");
}

#[test]
fn test_script_itemizer_paired_bracket_inheritance() {
    // 1. Opening '(' appears in Latin run -> matching ')' MUST inherit Latin even after Hangul!
    let text = "Hello (한글)";
    let runs = itemize_script_runs(text);
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].as_str(text), "Hello (");
    assert_eq!(runs[0].script, UScript::Latin);
    assert_eq!(runs[1].as_str(text), "한글");
    assert_eq!(runs[1].script, UScript::Hangul);
    assert_eq!(runs[2].as_str(text), ")");
    assert_eq!(runs[2].script, UScript::Latin);

    // 2. Leading bracket before any concrete script inherits the enclosed script (Hangul).
    let leading = "(한글)";
    let leading_runs = itemize_script_runs(leading);
    assert_eq!(leading_runs.len(), 1);
    assert_eq!(leading_runs[0].script, UScript::Hangul);
    assert_eq!(leading_runs[0].as_str(leading), "(한글)");

    // 3. Nested CJK + ASCII paired brackets: `「ABC (한글)」`
    let nested = "「ABC (한글)」";
    let nested_runs = itemize_script_runs(nested);
    // `「ABC (` -> Latin, `한글` -> Hangul, `)」「` -> `)` matches Latin `(` and `」` matches Latin `「`!
    assert_eq!(nested_runs.len(), 3);
    assert_eq!(nested_runs[0].script, UScript::Latin);
    assert_eq!(nested_runs[1].script, UScript::Hangul);
    assert_eq!(nested_runs[2].script, UScript::Latin);
    assert_eq!(nested_runs[2].as_str(nested), ")」");
}

#[test]
fn test_script_itemizer_uax51_vs15_vs16_presentation() {
    // U+2764 HEAVY BLACK HEART is text-default:
    // - with VS15 (U+FE0E) -> Text presentation
    // - with VS16 (U+FE0F) -> Emoji presentation
    let text = "A \u{2764}\u{FE0E} vs \u{2764}\u{FE0F} B";
    let runs = itemize_script_runs(text);

    let emoji_runs: Vec<&ScriptRun> = runs
        .iter()
        .filter(|r| r.presentation == EmojiPresentation::Emoji)
        .collect();
    assert_eq!(emoji_runs.len(), 1);
    assert_eq!(emoji_runs[0].as_str(text), "\u{2764}\u{FE0F}");

    // The VS15 heart stays in the surrounding Latin Text run!
    assert_eq!(runs[0].presentation, EmojiPresentation::Text);
    assert!(runs[0].as_str(text).contains("\u{2764}\u{FE0E}"));
}

#[test]
fn test_script_itemizer_zwj_skin_tone_flags_and_keycaps() {
    // Woman technologist with medium skin tone: 👩 + 🏽 (U+1F3FD) + ZWJ + 💻
    let zwj_emoji = "\u{1F469}\u{1F3FD}\u{200D}\u{1F4BB}";
    let text = format!("개발자 {zwj_emoji} 🇰🇷 1\u{FE0F}\u{20E3} 끝");
    let runs = itemize_script_runs(&text);

    // Find the ZWJ emoji run
    let zwj_run = runs
        .iter()
        .find(|r| r.as_str(&text) == zwj_emoji)
        .expect("ZWJ skin-tone emoji run");
    assert_eq!(zwj_run.presentation, EmojiPresentation::Emoji);
    assert!(zwj_run.is_zwj_sequence);
    assert!(zwj_run.has_skin_tone_modifier);

    // Verify regional indicator flag 🇰🇷 and keycap 1️⃣ are both classified as Emoji presentation
    assert!(
        runs.iter()
            .any(|r| r.presentation == EmojiPresentation::Emoji && r.as_str(&text) == "🇰🇷")
    );
    assert!(
        runs.iter()
            .any(|r| r.presentation == EmojiPresentation::Emoji
                && r.as_str(&text) == "1\u{FE0F}\u{20E3}")
    );
}

#[test]
fn test_malformed_tables_fail_gracefully_without_panics() {
    assert!(FvarTable::parse(&[]).is_none());
    assert!(FvarTable::parse(&[0, 2, 0, 0, 0, 16, 0, 0, 0, 1, 0, 20, 0, 0, 0, 0]).is_none());
    assert!(AvarTable::parse(&[0, 1, 0, 0, 0, 0, 0, 5]).is_none());
    assert!(HvarTable::parse(&[0, 1, 0, 0, 0, 0, 0, 99]).is_none());
    assert!(MvarTable::parse(&[0, 1, 0, 0, 0, 0, 0, 4, 0, 1, 0, 20]).is_none());
    assert!(CpalTable::parse(&[0, 2, 0, 1, 0, 1, 0, 1, 0, 0, 0, 12]).is_none());
    assert!(ColrTable::parse(&[0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
    assert!(SbixTable::parse(&[0, 1, 0, 0, 0, 0, 0, 1], 10).is_none());
    assert!(CblcTable::parse(&[0, 2, 0, 0, 0, 0, 0, 1]).is_none());
    assert!(CbdtTable::parse(&[0, 2, 0, 0]).is_none());
    assert!(itemize_script_runs("").is_empty());
}
