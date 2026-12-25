//! MS-WMF 16-bit record opcodes, headers (Aldus Placeable + `META_HEADER`),
//! and binary payload decoders per public `[MS-WMF]` specification.

use crate::emf::gdi::{
    GdiCharset, GdiFont, GdiRegion, decode_gdi_bytes, read_i16_le, read_u16_le, read_u32_le,
};
use crate::error::{Hwp2xError, Result};

/// Aldus Placeable Metafile magic (`0x9AC6CDD7`, little-endian `[0xD7, 0xCD, 0xC6, 0x9A]`).
pub const ALDUS_PLACEABLE_MAGIC: u32 = 0x9AC6_CDD7;

/// Maximum number of WMF records processed per playback (DoS cap).
pub const MAX_WMF_RECORDS: usize = 200_000;
/// Maximum number of vertices accepted in a single WMF polygon/polyline record.
pub const MAX_WMF_VERTICES: usize = 131_072;
/// Maximum number of concurrently allocated GDI objects in WMF object table.
pub const MAX_WMF_OBJECTS: usize = 4096;

// ============================================================================
// MS-WMF Record Function Constants (~70 opcodes)
// ============================================================================

pub const META_EOF: u16 = 0x0000;
pub const META_REALIZEPALETTE: u16 = 0x0035;
pub const META_SETPALENTRIES: u16 = 0x0037;
pub const META_SETBKMODE: u16 = 0x0102;
pub const META_SETMAPMODE: u16 = 0x0103;
pub const META_SETROP2: u16 = 0x0104;
pub const META_SETRELABS: u16 = 0x0105;
pub const META_SETPOLYFILLMODE: u16 = 0x0106;
pub const META_SETSTRETCHBLTMODE: u16 = 0x0107;
pub const META_SETTEXTCHAREXTRA: u16 = 0x0108;
pub const META_RESTOREDC: u16 = 0x0127;
pub const META_INVERTREGION: u16 = 0x012A;
pub const META_PAINTREGION: u16 = 0x012B;
pub const META_SELECTCLIPREGION: u16 = 0x012C;
pub const META_SELECTOBJECT: u16 = 0x012D;
pub const META_SETTEXTALIGN: u16 = 0x012E;
pub const META_RESIZEPALETTE: u16 = 0x0139;
pub const META_DIBCREATEPATTERNBRUSH: u16 = 0x0142;
pub const META_SETLAYOUT: u16 = 0x0149;
pub const META_DELETEOBJECT: u16 = 0x01F0;
pub const META_CREATEPATTERNBRUSH: u16 = 0x01F9;
pub const META_SETBKCOLOR: u16 = 0x0201;
pub const META_SETTEXTCOLOR: u16 = 0x0209;
pub const META_SETTEXTJUSTIFICATION: u16 = 0x020A;
pub const META_SETWINDOWORG: u16 = 0x020B;
pub const META_SETWINDOWEXT: u16 = 0x020C;
pub const META_SETVIEWPORTORG: u16 = 0x020D;
pub const META_SETVIEWPORTEXT: u16 = 0x020E;
pub const META_OFFSETWINDOWORG: u16 = 0x020F;
pub const META_OFFSETVIEWPORTORG: u16 = 0x0211;
pub const META_LINETO: u16 = 0x0213;
pub const META_MOVETO: u16 = 0x0214;
pub const META_OFFSETCLIPRGN: u16 = 0x0220;
pub const META_FILLREGION: u16 = 0x0228;
pub const META_SETMAPPERFLAGS: u16 = 0x0231;
pub const META_SELECTPALETTE: u16 = 0x0234;
pub const META_CREATEPENINDIRECT: u16 = 0x02FA;
pub const META_CREATEFONTINDIRECT: u16 = 0x02FB;
pub const META_CREATEBRUSHINDIRECT: u16 = 0x02FC;
pub const META_CREATEPALETTE: u16 = 0x00F7;
pub const META_SAVEDC: u16 = 0x001E;
pub const META_POLYGON: u16 = 0x0324;
pub const META_POLYLINE: u16 = 0x0325;
pub const META_SCALEWINDOWEXT: u16 = 0x0410;
pub const META_SCALEVIEWPORTEXT: u16 = 0x0412;
pub const META_EXCLUDECLIPRECT: u16 = 0x0415;
pub const META_INTERSECTCLIPRECT: u16 = 0x0416;
pub const META_ELLIPSE: u16 = 0x0418;
pub const META_FLOODFILL: u16 = 0x0419;
pub const META_RECTANGLE: u16 = 0x041B;
pub const META_SETPIXEL: u16 = 0x041F;
pub const META_FRAMEREGION: u16 = 0x0429;
pub const META_ANIMATEPALETTE: u16 = 0x0436;
pub const META_TEXTOUT: u16 = 0x0521;
pub const META_POLYPOLYGON: u16 = 0x0538;
pub const META_EXTFLOODFILL: u16 = 0x0548;
pub const META_ROUNDRECT: u16 = 0x061C;
pub const META_PATBLT: u16 = 0x061D;
pub const META_ESCAPE: u16 = 0x0626;
pub const META_CREATEREGION: u16 = 0x06FF;
pub const META_ARC: u16 = 0x0817;
pub const META_PIE: u16 = 0x081A;
pub const META_CHORD: u16 = 0x0830;
pub const META_BITBLT: u16 = 0x0922;
pub const META_DIBBITBLT: u16 = 0x0940;
pub const META_EXTTEXTOUT: u16 = 0x0A32;
pub const META_STRETCHBLT: u16 = 0x0B23;
pub const META_DIBSTRETCHBLT: u16 = 0x0B41;
pub const META_SETDIBTODEV: u16 = 0x0D33;
pub const META_STRETCHDIB: u16 = 0x0F43;

// META_ESCAPE sub-functions
pub const ESCAPE_NEWFRAME: u16 = 0x0001;
pub const ESCAPE_STARTDOC: u16 = 0x000A;
pub const ESCAPE_ENDDOC: u16 = 0x000B;
pub const ESCAPE_GETPHYSPAGESIZE: u16 = 0x000C;
pub const ESCAPE_MFCOMMENT: u16 = 0x000F;
pub const ESCAPE_SETLINECAP: u16 = 0x0015;
pub const ESCAPE_SETLINEJOIN: u16 = 0x0016;
pub const ESCAPE_SETMITERLIMIT: u16 = 0x0017;
pub const ESCAPE_BEGIN_PATH: u16 = 0x1000;
pub const ESCAPE_CLIP_TO_PATH: u16 = 0x1001;
pub const ESCAPE_END_PATH: u16 = 0x1002;
pub const ESCAPE_QUERYDIBSUPPORT: u16 = 0x0C01;

/// `META_ESCAPE_ENHANCED_METAFILE` identifier `"WMFC"` (`0x43464D57`).
pub const WMFC_COMMENT_SIGNATURE: u32 = 0x4346_4D57;

/// ExtTextOut option flags.
pub const ETO_OPAQUE: u16 = 0x0002;
pub const ETO_CLIPPED: u16 = 0x0004;

/// Parsed Aldus Placeable Metafile header (22 bytes).
#[derive(Debug, Clone, Copy)]
pub struct AldusHeader {
    pub left: i16,
    pub top: i16,
    pub right: i16,
    pub bottom: i16,
    pub inch: u16,
    pub checksum_valid: bool,
}

/// Parsed WMF standard header + optional Aldus placeable header.
#[derive(Debug, Clone, Copy)]
pub struct WmfHeaderInfo {
    pub aldus: Option<AldusHeader>,
    pub meta_type: u16,
    pub version: u16,
    pub num_objects: u16,
    pub records_start: usize,
}

/// Parse Aldus Placeable (optional) + standard 18-byte `META_HEADER`.
pub fn parse_wmf_headers(bytes: &[u8]) -> Result<WmfHeaderInfo> {
    if bytes.len() < 18 {
        return Err(Hwp2xError::InvalidFormat(
            "WMF buffer too short".to_string(),
        ));
    }

    let mut pos = 0usize;
    let mut aldus = None;

    if bytes.len() >= 22 && read_u32_le(bytes, 0) == Some(ALDUS_PLACEABLE_MAGIC) {
        let left = read_i16_le(bytes, 6).unwrap_or(0);
        let top = read_i16_le(bytes, 8).unwrap_or(0);
        let right = read_i16_le(bytes, 10).unwrap_or(0);
        let bottom = read_i16_le(bytes, 12).unwrap_or(0);
        let inch = read_u16_le(bytes, 14).unwrap_or(1440);
        let stored_cksum = read_u16_le(bytes, 20).unwrap_or(0);

        let mut computed = 0u16;
        for i in 0..10 {
            computed ^= read_u16_le(bytes, i * 2).unwrap_or(0);
        }
        aldus = Some(AldusHeader {
            left,
            top,
            right,
            bottom,
            inch,
            checksum_valid: computed == stored_cksum,
        });
        pos = 22;
    }

    if pos + 18 > bytes.len() {
        return Err(Hwp2xError::InvalidFormat(
            "Truncated WMF standard META_HEADER".to_string(),
        ));
    }

    let meta_type = read_u16_le(bytes, pos).unwrap_or(0);
    let hdr_words = read_u16_le(bytes, pos + 2).unwrap_or(0) as usize;
    let version = read_u16_le(bytes, pos + 4).unwrap_or(0);
    let num_objects = read_u16_le(bytes, pos + 10).unwrap_or(0);

    if (meta_type != 1 && meta_type != 2) || hdr_words < 9 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid WMF META_HEADER (type={meta_type}, header_words={hdr_words})"
        )));
    }

    let hdr_bytes = hdr_words
        .checked_mul(2)
        .ok_or_else(|| Hwp2xError::InvalidFormat("WMF header size overflow".to_string()))?;
    let records_start = pos
        .checked_add(hdr_bytes)
        .ok_or_else(|| Hwp2xError::InvalidFormat("WMF header offset overflow".to_string()))?;
    if records_start > bytes.len() {
        return Err(Hwp2xError::InvalidFormat(
            "WMF header size exceeds buffer length".to_string(),
        ));
    }

    Ok(WmfHeaderInfo {
        aldus,
        meta_type,
        version,
        num_objects,
        records_start,
    })
}

/// Fast lookahead pass when no Aldus Placeable bbox is present:
/// 1) Look for initial `META_SETWINDOWORG` / `META_SETWINDOWEXT`;
/// 2) If absent, compute bounding box from drawing record coordinates.
pub fn scan_initial_bounds(bytes: &[u8], start_pos: usize) -> Option<(f64, f64, f64, f64)> {
    let mut pos = start_pos;
    let mut ox = 0.0;
    let mut oy = 0.0;
    let mut ex = None;
    let mut ey = None;

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut saw_draw = false;

    let mut acc = |x: f64, y: f64| {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
        saw_draw = true;
    };

    for _ in 0..4096 {
        if pos + 6 > bytes.len() {
            break;
        }
        let words = read_u32_le(bytes, pos).unwrap_or(0) as usize;
        let func = read_u16_le(bytes, pos + 4).unwrap_or(0);
        if words < 3 || func == META_EOF {
            break;
        }
        let Some(rec_bytes) = words.checked_mul(2) else {
            break;
        };
        if pos.checked_add(rec_bytes).is_none_or(|e| e > bytes.len()) {
            break;
        }
        let params = &bytes[pos + 6..pos + rec_bytes];
        match func {
            META_SETWINDOWORG if params.len() >= 4 && ex.is_none() => {
                oy = f64::from(read_i16_le(params, 0).unwrap_or(0));
                ox = f64::from(read_i16_le(params, 2).unwrap_or(0));
            }
            META_SETWINDOWEXT if params.len() >= 4 && ex.is_none() => {
                ey = Some(f64::from(read_i16_le(params, 0).unwrap_or(0)));
                ex = Some(f64::from(read_i16_le(params, 2).unwrap_or(0)));
                break;
            }
            META_MOVETO | META_LINETO if params.len() >= 4 => {
                acc(
                    f64::from(read_i16_le(params, 2).unwrap_or(0)),
                    f64::from(read_i16_le(params, 0).unwrap_or(0)),
                );
            }
            META_RECTANGLE | META_ELLIPSE if params.len() >= 8 => {
                acc(
                    f64::from(read_i16_le(params, 6).unwrap_or(0)),
                    f64::from(read_i16_le(params, 4).unwrap_or(0)),
                );
                acc(
                    f64::from(read_i16_le(params, 2).unwrap_or(0)),
                    f64::from(read_i16_le(params, 0).unwrap_or(0)),
                );
            }
            META_POLYGON | META_POLYLINE if params.len() >= 2 => {
                let cnt = (read_i16_le(params, 0).unwrap_or(0).max(0) as usize).min(256);
                for i in 0..cnt {
                    if let (Some(x), Some(y)) = (
                        read_i16_le(params, 2 + i * 4),
                        read_i16_le(params, 4 + i * 4),
                    ) {
                        acc(f64::from(x), f64::from(y));
                    }
                }
            }
            _ => {}
        }
        pos += rec_bytes;
    }

    if let (Some(w), Some(h)) = (ex, ey)
        && w.abs() > 1e-6
        && h.abs() > 1e-6
    {
        return Some((ox, oy, w, h));
    }
    if saw_draw && min_x.is_finite() && max_x.is_finite() {
        let w = (max_x - min_x).abs().max(1.0);
        let h = (max_y - min_y).abs().max(1.0);
        return Some((min_x, min_y, w, h));
    }
    None
}

/// Parse a WMF `META_CREATEFONTINDIRECT` payload (`Font` object, minimum 18 bytes).
pub fn parse_wmf_font(params: &[u8]) -> Option<GdiFont> {
    if params.len() < 18 {
        return None;
    }
    let height = i32::from(read_i16_le(params, 0)?);
    let width = i32::from(read_i16_le(params, 2)?);
    let escapement = i32::from(read_i16_le(params, 4)?);
    let orientation = i32::from(read_i16_le(params, 6)?);
    let weight = i32::from(read_i16_le(params, 8)?);
    let italic = params[10] != 0;
    let underline = params[11] != 0;
    let strikeout = params[12] != 0;
    let charset = GdiCharset::from_u8(params[13]);
    let face_raw = &params[18..params.len().min(50)];
    let face_name = decode_gdi_bytes(face_raw, charset);
    Some(GdiFont {
        height,
        width,
        escapement_tenths: escapement,
        orientation_tenths: orientation,
        weight,
        italic,
        underline,
        strikeout,
        charset,
        face_name: if face_name.trim().is_empty() {
            "sans-serif".to_string()
        } else {
            face_name
        },
    })
}

/// Parse a WMF `META_CREATEREGION` scanline region record (`[MS-WMF]` 2.2.2.19).
pub fn parse_wmf_region(params: &[u8]) -> Option<GdiRegion> {
    if params.len() < 22 {
        return None;
    }
    // Header: nextInChain(2), ObjectType(2), ObjectCount(4), RegionSize(2), ScanCount(2),
    // maxScan(2), BoundingRectangle (left, top, right, bottom as i16: 8 bytes) => 22 bytes total.
    let scan_count = read_u16_le(params, 10)? as usize;
    let b_left = f64::from(read_i16_le(params, 14)?);
    let b_top = f64::from(read_i16_le(params, 16)?);
    let b_right = f64::from(read_i16_le(params, 18)?);
    let b_bottom = f64::from(read_i16_le(params, 20)?);

    let mut rects = Vec::new();
    let mut off = 22usize;
    for _ in 0..scan_count.min(4096) {
        if off + 6 > params.len() {
            break;
        }
        let count = read_u16_le(params, off)? as usize;
        let top = f64::from(read_i16_le(params, off + 2)?);
        let bottom = f64::from(read_i16_le(params, off + 4)?);
        off += 6;
        let pairs = count / 2;
        for _ in 0..pairs.min(1024) {
            if off + 4 > params.len() {
                break;
            }
            let x_l = f64::from(read_i16_le(params, off)?);
            let x_r = f64::from(read_i16_le(params, off + 2)?);
            off += 4;
            rects.push((x_l, top, x_r, bottom));
        }
        // Trailing Count2 field (2 bytes)
        off = off.saturating_add(2);
    }

    if rects.is_empty() {
        Some(GdiRegion::from_rect(b_left, b_top, b_right, b_bottom))
    } else {
        Some(GdiRegion {
            bounds: (b_left, b_top, b_right, b_bottom),
            rects,
        })
    }
}
