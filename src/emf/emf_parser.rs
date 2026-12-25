//! Clean-room 32-bit Windows Enhanced Metafile (`[MS-EMF]`) playback engine (~100 opcodes).
//!
//! Features:
//! - Physical `rclFrame` (0.01 mm) viewport calibration with saturating-sub overflow defense
//! - Dual-mode EMF+ (`EMR_COMMENT` `"EMF+"`) dispatch with fail-closed fallback to GDI EMF
//! - Full 2D `Matrix2D` world transform (`SetWorldTransform`/`ModifyWorldTransform`) + window/viewport mapping
//! - `SaveDC`/`RestoreDC` stack (both negative relative and positive 1-based absolute levels)
//! - All stock objects (`0x8000_0000..=0x8000_0013`) + dynamic object handles (`CreatePen`, `ExtCreatePen`,
//!   `CreateBrushIndirect`, `CreateDibPatternBrushPt`, `CreateMonoBrush`, `ExtCreateFontIndirectW`, `CreatePalette`)
//! - Full 32-bit & 16-bit vector primitives (`MoveToEx`, `LineTo`, `Rectangle`, `RoundRect`, `Ellipse`,
//!   `Arc`, `ArcTo`, `Chord`, `Pie`, `AngleArc`, `Polyline`/`16`, `PolylineTo`/`16`, `Polygon`/`16`,
//!   `PolyPolygon`/`16`, `PolyPolyline`/`16`, `PolyBezier`/`16`, `PolyBezierTo`/`16`, `PolyDraw`/`16`, `SetPixelV`)
//! - Complete Path Engine (`BeginPath`, `EndPath`, `CloseFigure`, `AbortPath`, `FlattenPath`, `WidenPath`,
//!   `FillPath`, `StrokePath`, `StrokeAndFillPath`, `SelectClipPath`)
//! - Clipping & Regions (`IntersectClipRect`, `ExcludeClipRect`, `OffsetClipRgn`, `ExtSelectClipRgn` with
//!   empty-data `RGN_COPY` reset, `FillRgn`, `FrameRgn`, `PaintRgn`, `InvertRgn`)
//! - Text (`ExtTextOutW`/`A`, `PolyTextOutW`/`A`, `SmallTextOut` with `Dx`/`ETO_PDY`/`ETO_OPAQUE`/`ETO_CLIPPED`)
//! - Raster & Gradients (`StretchDIBits`, `SetDIBitsToDevice`, `BitBlt`, `StretchBlt`, `MaskBlt`, `PlgBlt`,
//!   `AlphaBlend`, `TransparentBlt`, `GradientFill` H/V linear & triangle mesh)

use crate::emf::dib::{ROP3_BLACKNESS, ROP3_PATCOPY, ROP3_SRCCOPY, ROP3_WHITENESS, decode_dib};
use crate::emf::emf_plus;
use crate::emf::gdi::{
    ArcDirection, BkMode, GdiBrush, GdiCharset, GdiDcStack, GdiDcState, GdiFont, GdiPalette,
    GdiPen, GdiRegion, MapMode, Matrix2D, PolyFillMode, RegionCombineMode, Rop2, StockObject,
    TextAlign, decode_gdi_bytes, decode_utf16le, read_f32_le, read_i16_le, read_i32_le,
    read_u16_le, read_u32_le, resolve_stock_object,
};
use crate::emf::path::{
    ArcMode, PathEngine, angle_arc_path, ellipse_to_beziers, gdi_arc_path, rect_to_path,
    round_rect_to_beziers,
};
use crate::emf::render::{MetafileScene, PaintSink, SceneFill};
use crate::error::{Hwp2xError, Result};
use crate::paint::PathCmd;
use crate::units::ColorRef;
use std::collections::HashMap;

/// Maximum EMF records processed per playback (DoS guard).
pub const MAX_EMF_RECORDS: usize = 200_000;
/// Maximum vertices accepted per polygon/polyline/bezier record.
pub const MAX_EMF_VERTICES: usize = 131_072;
/// Maximum dynamic GDI handles stored in the object table.
pub const MAX_EMF_OBJECTS: usize = 8192;
/// Maximum metafile recursion depth (nested EMF / EMF+).
pub const MAX_RECURSION_DEPTH: u8 = 16;

// ============================================================================
// MS-EMF Record Type Constants (~100 opcodes)
// ============================================================================

pub const EMR_HEADER: u32 = 1;
pub const EMR_POLYBEZIER: u32 = 2;
pub const EMR_POLYGON: u32 = 3;
pub const EMR_POLYLINE: u32 = 4;
pub const EMR_POLYBEZIERTO: u32 = 5;
pub const EMR_POLYLINETO: u32 = 6;
pub const EMR_POLYPOLYLINE: u32 = 7;
pub const EMR_POLYPOLYGON: u32 = 8;
pub const EMR_SETWINDOWEXTEX: u32 = 9;
pub const EMR_SETWINDOWORGEX: u32 = 10;
pub const EMR_SETVIEWPORTEXTEX: u32 = 11;
pub const EMR_SETVIEWPORTORGEX: u32 = 12;
pub const EMR_SETBRUSHORGEX: u32 = 13;
pub const EMR_EOF: u32 = 14;
pub const EMR_SETPIXELV: u32 = 15;
pub const EMR_SETMAPMODE: u32 = 17;
pub const EMR_SETBKMODE: u32 = 18;
pub const EMR_SETPOLYFILLMODE: u32 = 19;
pub const EMR_SETROP2: u32 = 20;
pub const EMR_SETSTRETCHBLTMODE: u32 = 21;
pub const EMR_SETTEXTALIGN: u32 = 22;
pub const EMR_SETTEXTCOLOR: u32 = 24;
pub const EMR_SETBKCOLOR: u32 = 25;
pub const EMR_OFFSETCLIPRGN: u32 = 26;
pub const EMR_MOVETOEX: u32 = 27;
pub const EMR_SETMETARGN: u32 = 28;
pub const EMR_EXCLUDECLIPRECT: u32 = 29;
pub const EMR_INTERSECTCLIPRECT: u32 = 30;
pub const EMR_SCALEWINDOWEXTEX: u32 = 31;
pub const EMR_SCALEVIEWPORTEXTEX: u32 = 32;
pub const EMR_SAVEDC: u32 = 33;
pub const EMR_RESTOREDC: u32 = 34;
pub const EMR_SETWORLDTRANSFORM: u32 = 35;
pub const EMR_MODIFYWORLDTRANSFORM: u32 = 36;
pub const EMR_SELECTOBJECT: u32 = 37;
pub const EMR_CREATEPEN: u32 = 38;
pub const EMR_CREATEBRUSHINDIRECT: u32 = 39;
pub const EMR_DELETEOBJECT: u32 = 40;
pub const EMR_ANGLEARC: u32 = 41;
pub const EMR_ELLIPSE: u32 = 42;
pub const EMR_RECTANGLE: u32 = 43;
pub const EMR_ROUNDRECT: u32 = 44;
pub const EMR_ARC: u32 = 45;
pub const EMR_CHORD: u32 = 46;
pub const EMR_PIE: u32 = 47;
pub const EMR_SELECTPALETTE: u32 = 48;
pub const EMR_CREATEPALETTE: u32 = 49;
pub const EMR_SETPALETTEENTRIES: u32 = 50;
pub const EMR_RESIZEPALETTE: u32 = 51;
pub const EMR_REALIZEPALETTE: u32 = 52;
pub const EMR_LINETO: u32 = 54;
pub const EMR_ARCTO: u32 = 55;
pub const EMR_POLYDRAW: u32 = 56;
pub const EMR_SETARCDIRECTION: u32 = 57;
pub const EMR_SETMITERLIMIT: u32 = 58;
pub const EMR_BEGINPATH: u32 = 59;
pub const EMR_ENDPATH: u32 = 60;
pub const EMR_CLOSEFIGURE: u32 = 61;
pub const EMR_FILLPATH: u32 = 62;
pub const EMR_STROKEANDFILLPATH: u32 = 63;
pub const EMR_STROKEPATH: u32 = 64;
pub const EMR_FLATTENPATH: u32 = 65;
pub const EMR_WIDENPATH: u32 = 66;
pub const EMR_SELECTCLIPPATH: u32 = 67;
pub const EMR_ABORTPATH: u32 = 68;
pub const EMR_COMMENT: u32 = 70;
pub const EMR_FILLRGN: u32 = 71;
pub const EMR_FRAMERGN: u32 = 72;
pub const EMR_INVERTRGN: u32 = 73;
pub const EMR_PAINTRGN: u32 = 74;
pub const EMR_EXTSELECTCLIPRGN: u32 = 75;
pub const EMR_BITBLT: u32 = 76;
pub const EMR_STRETCHBLT: u32 = 77;
pub const EMR_MASKBLT: u32 = 78;
pub const EMR_PLGBLT: u32 = 79;
pub const EMR_SETDIBITSTODEVICE: u32 = 80;
pub const EMR_STRETCHDIBITS: u32 = 81;
pub const EMR_EXTCREATEFONTINDIRECTW: u32 = 82;
pub const EMR_EXTTEXTOUTA: u32 = 83;
pub const EMR_EXTTEXTOUTW: u32 = 84;
pub const EMR_POLYBEZIER16: u32 = 85;
pub const EMR_POLYGON16: u32 = 86;
pub const EMR_POLYLINE16: u32 = 87;
pub const EMR_POLYBEZIERTO16: u32 = 88;
pub const EMR_POLYLINETO16: u32 = 89;
pub const EMR_POLYPOLYLINE16: u32 = 90;
pub const EMR_POLYPOLYGON16: u32 = 91;
pub const EMR_POLYDRAW16: u32 = 92;
pub const EMR_CREATEMONOBRUSH: u32 = 93;
pub const EMR_CREATEDIBPATTERNBRUSHPT: u32 = 94;
pub const EMR_EXTCREATEPEN: u32 = 95;
pub const EMR_POLYTEXTOUTA: u32 = 96;
pub const EMR_POLYTEXTOUTW: u32 = 97;
pub const EMR_SETICMMODE: u32 = 98;
pub const EMR_SMALLTEXTOUT: u32 = 108;
pub const EMR_ALPHABLEND: u32 = 114;
pub const EMR_SETLAYOUT: u32 = 115;
pub const EMR_TRANSPARENTBLT: u32 = 116;
pub const EMR_GRADIENTFILL: u32 = 118;

// ModifyWorldTransform modes
const MWT_IDENTITY: u32 = 1;
const MWT_LEFTMULTIPLY: u32 = 2;
const MWT_RIGHTMULTIPLY: u32 = 3;
const MWT_SET: u32 = 4;

// ExtTextOut flags
const ETO_OPAQUE: u32 = 0x0002;
const ETO_CLIPPED: u32 = 0x0004;
const ETO_PDY: u32 = 0x2000;

// SmallTextOut flags
const ETO_SMALL_CHARS: u32 = 0x0200;
const ETO_NO_RECT: u32 = 0x0100;

// GradientFill modes
const GRADIENT_FILL_RECT_H: u32 = 0;
const GRADIENT_FILL_RECT_V: u32 = 1;
const GRADIENT_FILL_TRIANGLE: u32 = 2;

// PolyDraw point type flags
const PT_CLOSEFIGURE: u8 = 0x01;
const PT_LINETO: u8 = 0x02;
const PT_BEZIERTO: u8 = 0x04;
const PT_MOVETO: u8 = 0x06;

#[derive(Debug, Clone)]
enum EmfObject {
    Pen(GdiPen),
    Brush(GdiBrush),
    Font(GdiFont),
    Palette(GdiPalette),
}

/// Parsed EMF header bounds in device units.
#[derive(Debug, Clone, Copy)]
pub struct EmfViewportFrame {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// Extract calibrated source viewport bounds from an `EMR_HEADER`, preferring physical
/// `rclFrame` (0.01 mm) projected through `szlDevice`/`szlMillimeters`, with saturating-sub
/// overflow defense and `rclBounds` fallback.
pub fn parse_emf_header_frame(bytes: &[u8]) -> Result<EmfViewportFrame> {
    if bytes.len() < 88 {
        return Err(Hwp2xError::InvalidFormat(
            "EMF buffer too short".to_string(),
        ));
    }
    let rec_type = read_u32_le(bytes, 0).unwrap_or(0);
    if rec_type != EMR_HEADER {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid EMF header record type: {rec_type}"
        )));
    }

    // rclBounds (device units)
    let b_left = read_i32_le(bytes, 8).unwrap_or(0);
    let b_top = read_i32_le(bytes, 12).unwrap_or(0);
    let b_right = read_i32_le(bytes, 16).unwrap_or(0);
    let b_bottom = read_i32_le(bytes, 20).unwrap_or(0);

    // rclFrame (0.01 mm HIMETRIC units)
    let f_left = read_i32_le(bytes, 24).unwrap_or(0);
    let f_top = read_i32_le(bytes, 28).unwrap_or(0);
    let f_right = read_i32_le(bytes, 32).unwrap_or(0);
    let f_bottom = read_i32_le(bytes, 36).unwrap_or(0);

    let dev_cx = read_i32_le(bytes, 72).unwrap_or(0);
    let dev_cy = read_i32_le(bytes, 76).unwrap_or(0);
    let mm_cx = read_i32_le(bytes, 80).unwrap_or(0);
    let mm_cy = read_i32_le(bytes, 84).unwrap_or(0);

    let fw = f_right.saturating_sub(f_left);
    let fh = f_bottom.saturating_sub(f_top);
    if dev_cx > 0 && dev_cy > 0 && mm_cx > 0 && mm_cy > 0 && fw > 0 && fh > 0 {
        let sx = f64::from(dev_cx) / (100.0 * f64::from(mm_cx));
        let sy = f64::from(dev_cy) / (100.0 * f64::from(mm_cy));
        let left = f64::from(f_left) * sx;
        let top = f64::from(f_top) * sy;
        let width = (f64::from(fw) * sx).abs().max(1.0);
        let height = (f64::from(fh) * sy).abs().max(1.0);
        if left.is_finite() && top.is_finite() && width.is_finite() && height.is_finite() {
            return Ok(EmfViewportFrame {
                left,
                top,
                width,
                height,
            });
        }
    }

    // Fallback to rclBounds with saturating-sub overflow defense
    let bw = f64::from(b_right.saturating_sub(b_left)).abs().max(1.0);
    let bh = f64::from(b_bottom.saturating_sub(b_top)).abs().max(1.0);
    Ok(EmfViewportFrame {
        left: f64::from(b_left),
        top: f64::from(b_top),
        width: bw,
        height: bh,
    })
}

/// Parse an EMF (or dual-mode EMF+) binary buffer into a structured [`MetafileScene`].
pub fn parse_emf_to_scene(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<MetafileScene> {
    parse_emf_to_scene_with_depth(bytes, dest_x, dest_y, dest_w, dest_h, 0)
}

pub(crate) fn parse_emf_to_scene_with_depth(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
    recursion_depth: u8,
) -> Result<MetafileScene> {
    if recursion_depth > MAX_RECURSION_DEPTH {
        return Err(Hwp2xError::InvalidFormat(
            "EMF recursion depth limit exceeded".to_string(),
        ));
    }

    let frame = parse_emf_header_frame(bytes)?;

    // Attempt complete EMF+ playback first; fail closed to standard GDI EMF if incomplete
    // or if GetDC interleaves GDI drawing.
    if let Some(scene) =
        emf_plus::try_parse_emf_plus(bytes, dest_x, dest_y, dest_w, dest_h, recursion_depth)
    {
        return Ok(scene);
    }

    let mut player = EmfPlayer::new(frame, dest_x, dest_y, dest_w, dest_h);
    player.play(bytes);
    Ok(player.finish())
}

struct EmfPlayer {
    dc: GdiDcState,
    stack: GdiDcStack,
    objects: HashMap<u32, EmfObject>,
    path: PathEngine,
    sink: PaintSink,
    frame_to_dest: Matrix2D,
}

impl EmfPlayer {
    fn new(frame: EmfViewportFrame, dest_x: f64, dest_y: f64, dest_w: f64, dest_h: f64) -> Self {
        let sx = dest_w / frame.width.max(1.0);
        let sy = dest_h / frame.height.max(1.0);
        let frame_to_dest = Matrix2D::new(
            sx,
            0.0,
            0.0,
            sy,
            dest_x - frame.left * sx,
            dest_y - frame.top * sy,
        );
        Self {
            dc: GdiDcState::default(),
            stack: GdiDcStack::new(),
            objects: HashMap::new(),
            path: PathEngine::new(),
            sink: PaintSink::new(dest_x, dest_y, dest_w, dest_h),
            frame_to_dest,
        }
    }

    /// Total Logical -> Device -> Output transform matrix.
    fn total_matrix(&self) -> Matrix2D {
        self.dc
            .logical_to_device_matrix()
            .multiply(self.frame_to_dest)
    }

    fn map_pt(&self, lx: f64, ly: f64) -> (f64, f64) {
        self.total_matrix().transform_point(lx, ly)
    }

    fn map_device_pt(&self, dx: f64, dy: f64) -> (f64, f64) {
        self.frame_to_dest.transform_point(dx, dy)
    }

    fn stroke_scale(&self) -> f64 {
        self.total_matrix().scale_factor().max(1e-6)
    }

    fn scale_xy(&self) -> (f64, f64) {
        let m = self.total_matrix();
        let sx = (m.m11 * m.m11 + m.m12 * m.m12).sqrt();
        let sy = (m.m21 * m.m21 + m.m22 * m.m22).sqrt();
        (sx.max(1e-6), sy.max(1e-6))
    }

    fn play(&mut self, bytes: &[u8]) {
        let mut pos = 0usize;
        let mut rec_count = 0usize;

        while pos + 8 <= bytes.len() && rec_count < MAX_EMF_RECORDS {
            rec_count += 1;
            let rtype = read_u32_le(bytes, pos).unwrap_or(0);
            let rsize = read_u32_le(bytes, pos + 4).unwrap_or(0) as usize;
            if rsize < 8 || !rsize.is_multiple_of(4) {
                break;
            }
            if pos.checked_add(rsize).is_none_or(|e| e > bytes.len()) {
                break;
            }
            let rec = &bytes[pos..pos + rsize];
            let body = &rec[8..];

            if rtype == EMR_EOF {
                break;
            }
            self.dispatch(rtype, rec, body);
            pos += rsize;
        }
    }

    fn finish(self) -> MetafileScene {
        self.sink.finish()
    }

    fn dispatch(&mut self, rtype: u32, rec: &[u8], body: &[u8]) {
        match rtype {
            EMR_HEADER | EMR_COMMENT | EMR_SETICMMODE | EMR_SETMETARGN | EMR_REALIZEPALETTE => {}

            // ================================================================
            // DC Stack, Mapping & Transforms
            // ================================================================
            EMR_SAVEDC => {
                self.stack.save(&self.dc);
            }
            EMR_RESTOREDC => {
                if let Some(rel) = read_i32_le(body, 0) {
                    self.stack.restore(rel, &mut self.dc);
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            EMR_SETMAPMODE => {
                if let Some(m) = read_u32_le(body, 0).and_then(MapMode::from_u32) {
                    self.dc.set_map_mode(m);
                }
            }
            EMR_SETWINDOWORGEX => {
                if let (Some(x), Some(y)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    self.dc.window_org = (f64::from(x), f64::from(y));
                }
            }
            EMR_SETWINDOWEXTEX => {
                if let (Some(cx), Some(cy)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    if cx != 0 {
                        self.dc.window_ext.0 = f64::from(cx);
                        self.dc.has_window_ext = true;
                    }
                    if cy != 0 {
                        self.dc.window_ext.1 = f64::from(cy);
                        self.dc.has_window_ext = true;
                    }
                }
            }
            EMR_SETVIEWPORTORGEX => {
                if let (Some(x), Some(y)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    self.dc.viewport_org = (f64::from(x), f64::from(y));
                }
            }
            EMR_SETVIEWPORTEXTEX => {
                if let (Some(cx), Some(cy)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    if cx != 0 {
                        self.dc.viewport_ext.0 = f64::from(cx);
                        self.dc.has_viewport_ext = true;
                    }
                    if cy != 0 {
                        self.dc.viewport_ext.1 = f64::from(cy);
                        self.dc.has_viewport_ext = true;
                    }
                }
            }
            EMR_SCALEWINDOWEXTEX => {
                if let (Some(xn), Some(xd), Some(yn), Some(yd)) = (
                    read_i32_le(body, 0),
                    read_i32_le(body, 4),
                    read_i32_le(body, 8),
                    read_i32_le(body, 12),
                ) {
                    self.dc.scale_window_ext(
                        f64::from(xn),
                        f64::from(xd),
                        f64::from(yn),
                        f64::from(yd),
                    );
                }
            }
            EMR_SCALEVIEWPORTEXTEX => {
                if let (Some(xn), Some(xd), Some(yn), Some(yd)) = (
                    read_i32_le(body, 0),
                    read_i32_le(body, 4),
                    read_i32_le(body, 8),
                    read_i32_le(body, 12),
                ) {
                    self.dc.scale_viewport_ext(
                        f64::from(xn),
                        f64::from(xd),
                        f64::from(yn),
                        f64::from(yd),
                    );
                }
            }
            EMR_SETWORLDTRANSFORM => {
                if let Some(m) = read_xform(body, 0) {
                    self.dc.world_xform = m;
                }
            }
            EMR_MODIFYWORLDTRANSFORM => {
                if let Some(mode) = read_u32_le(body, 24) {
                    match mode {
                        MWT_IDENTITY => self.dc.world_xform = Matrix2D::IDENTITY,
                        MWT_LEFTMULTIPLY => {
                            if let Some(m) = read_xform(body, 0) {
                                self.dc.world_xform = self.dc.world_xform.left_multiply(m);
                            }
                        }
                        MWT_RIGHTMULTIPLY => {
                            if let Some(m) = read_xform(body, 0) {
                                self.dc.world_xform = self.dc.world_xform.right_multiply(m);
                            }
                        }
                        MWT_SET => {
                            if let Some(m) = read_xform(body, 0) {
                                self.dc.world_xform = m;
                            }
                        }
                        _ => {}
                    }
                }
            }
            EMR_SETBRUSHORGEX => {
                if let (Some(x), Some(y)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    self.dc.brush_origin = (f64::from(x), f64::from(y));
                }
            }

            // ================================================================
            // Drawing State Setters
            // ================================================================
            EMR_SETBKMODE => {
                if let Some(m) = read_u32_le(body, 0) {
                    self.dc.bk_mode = BkMode::from_u32(m);
                }
            }
            EMR_SETPOLYFILLMODE => {
                if let Some(m) = read_u32_le(body, 0) {
                    self.dc.poly_fill_mode = PolyFillMode::from_u32(m);
                }
            }
            EMR_SETROP2 => {
                if let Some(r) = read_u32_le(body, 0) {
                    self.dc.rop2 = Rop2(r as u16);
                }
            }
            EMR_SETSTRETCHBLTMODE => {
                if let Some(m) = read_u32_le(body, 0) {
                    self.dc.stretch_blt_mode = m;
                }
            }
            EMR_SETTEXTALIGN => {
                if let Some(a) = read_u32_le(body, 0) {
                    self.dc.text_align = TextAlign(a);
                }
            }
            EMR_SETTEXTCOLOR => {
                if let Some(c) = read_u32_le(body, 0) {
                    self.dc.text_color = ColorRef::from_hwp_bgr(c);
                }
            }
            EMR_SETBKCOLOR => {
                if let Some(c) = read_u32_le(body, 0) {
                    self.dc.bk_color = ColorRef::from_hwp_bgr(c);
                }
            }
            EMR_SETARCDIRECTION => {
                if let Some(d) = read_u32_le(body, 0) {
                    self.dc.arc_direction = ArcDirection::from_u32(d);
                }
            }
            EMR_SETMITERLIMIT => {
                if let Some(bits) = read_u32_le(body, 0) {
                    // EMR_SETMITERLIMIT stores eMiterLimit as float32 (or integer in legacy files)
                    let f = f32::from_bits(bits);
                    if f.is_finite() && (0.5..=1000.0).contains(&f) {
                        self.dc.miter_limit = f64::from(f);
                    } else if (1..=1000).contains(&bits) {
                        self.dc.miter_limit = f64::from(bits);
                    }
                }
            }
            EMR_SETLAYOUT => {
                if let Some(l) = read_u32_le(body, 0) {
                    self.dc.layout_rtl = (l & 1) != 0;
                }
            }

            // ================================================================
            // GDI Objects & Stock Objects
            // ================================================================
            EMR_CREATEPEN => {
                if let (Some(ih), Some(style), Some(w), Some(col)) = (
                    read_u32_le(body, 0),
                    read_u32_le(body, 4),
                    read_i32_le(body, 8),
                    read_u32_le(body, 16),
                ) {
                    let pen = GdiPen::from_gdi_style(
                        style,
                        f64::from(w.unsigned_abs()),
                        ColorRef::from_hwp_bgr(col),
                        Vec::new(),
                    );
                    if self.objects.len() < MAX_EMF_OBJECTS {
                        self.objects.insert(ih, EmfObject::Pen(pen));
                    }
                }
            }
            EMR_EXTCREATEPEN => {
                // body: ihPen(0), offBmi(4), cbBmi(8), offBits(12), cbBits(16),
                // elp.elpPenStyle(20), elp.elpWidth(24), elp.elpBrushStyle(28),
                // elp.elpColor(32), elp.elpHatch(36), elp.elpNumEntries(40), elpStyleEntry[44..]
                if body.len() >= 44
                    && let (Some(ih), Some(style), Some(w), Some(bstyle), Some(col), Some(n_ent)) = (
                        read_u32_le(body, 0),
                        read_u32_le(body, 20),
                        read_u32_le(body, 24),
                        read_u32_le(body, 28),
                        read_u32_le(body, 32),
                        read_u32_le(body, 40),
                    )
                {
                    let mut dashes = Vec::new();
                    let count = (n_ent as usize).min(64);
                    for i in 0..count {
                        if let Some(d) = read_u32_le(body, 44 + i * 4) {
                            dashes.push(f64::from(d.max(1)));
                        }
                    }
                    let mut pen = GdiPen::from_gdi_style(
                        style,
                        f64::from(w),
                        ColorRef::from_hwp_bgr(col),
                        dashes,
                    );
                    if bstyle == 1 {
                        pen.is_null = true;
                        pen.style = crate::model::BorderLineKind::None;
                    }
                    if self.objects.len() < MAX_EMF_OBJECTS {
                        self.objects.insert(ih, EmfObject::Pen(pen));
                    }
                }
            }
            EMR_CREATEBRUSHINDIRECT => {
                if let (Some(ih), Some(style), Some(col)) = (
                    read_u32_le(body, 0),
                    read_u32_le(body, 4),
                    read_u32_le(body, 8),
                ) {
                    let hatch = read_u32_le(body, 12).unwrap_or(0);
                    let brush = GdiBrush::from_log_brush(style, ColorRef::from_hwp_bgr(col), hatch);
                    if self.objects.len() < MAX_EMF_OBJECTS {
                        self.objects.insert(ih, EmfObject::Brush(brush));
                    }
                }
            }
            EMR_CREATEDIBPATTERNBRUSHPT | EMR_CREATEMONOBRUSH => {
                // body: ihBrush(0), iUsage(4), offBmi(8), cbBmi(12), offBits(16), cbBits(20)
                if let (Some(ih), Some(off_bmi), Some(cb_bmi), Some(off_bits), Some(cb_bits)) = (
                    read_u32_le(body, 0),
                    read_u32_le(body, 8),
                    read_u32_le(body, 12),
                    read_u32_le(body, 16),
                    read_u32_le(body, 20),
                ) {
                    let brush = extract_slice(rec, off_bmi, cb_bmi)
                        .zip(extract_slice(rec, off_bits, cb_bits))
                        .and_then(|(bmi, bits)| decode_dib(bmi, bits))
                        .map(|dib| GdiBrush::Pattern {
                            bitmap: dib.into_rgba_bitmap(),
                        })
                        .unwrap_or(GdiBrush::Null);
                    if self.objects.len() < MAX_EMF_OBJECTS {
                        self.objects.insert(ih, EmfObject::Brush(brush));
                    }
                }
            }
            EMR_EXTCREATEFONTINDIRECTW => {
                // body: ihFont(0), LogFontW starts at body[4..]:
                // lfHeight(4), lfWidth(8), lfEscapement(12), lfOrientation(16), lfWeight(20),
                // lfItalic(24), lfUnderline(25), lfStrikeOut(26), lfCharSet(27),
                // lfFaceName starts at body[32..] (32 UTF-16LE chars = 64 bytes)
                if body.len() >= 96
                    && let Some(ih) = read_u32_le(body, 0)
                {
                    let height = read_i32_le(body, 4).unwrap_or(-12);
                    let width = read_i32_le(body, 8).unwrap_or(0);
                    let escapement = read_i32_le(body, 12).unwrap_or(0);
                    let orientation = read_i32_le(body, 16).unwrap_or(0);
                    let weight = read_i32_le(body, 20).unwrap_or(400);
                    let italic = body[24] != 0;
                    let underline = body[25] != 0;
                    let strikeout = body[26] != 0;
                    let charset = GdiCharset::from_u8(body[27]);
                    let face_name = decode_utf16le(&body[32..96], true);
                    let font = GdiFont {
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
                    };
                    if self.objects.len() < MAX_EMF_OBJECTS {
                        self.objects.insert(ih, EmfObject::Font(font));
                    }
                }
            }
            EMR_CREATEPALETTE => {
                if let (Some(ih), Some(cnt)) = (read_u32_le(body, 0), read_u16_le(body, 6)) {
                    let mut entries = Vec::new();
                    for i in 0..usize::from(cnt).min(256) {
                        let off = 8 + i * 4;
                        if off + 3 <= body.len() {
                            entries.push(ColorRef::rgb(body[off], body[off + 1], body[off + 2]));
                        }
                    }
                    if self.objects.len() < MAX_EMF_OBJECTS {
                        self.objects
                            .insert(ih, EmfObject::Palette(GdiPalette { entries }));
                    }
                }
            }
            EMR_SELECTPALETTE => {
                if let Some(ih) = read_u32_le(body, 0) {
                    if let Some(StockObject::Palette(pal)) = resolve_stock_object(ih) {
                        self.dc.palette = pal;
                    } else if let Some(EmfObject::Palette(pal)) = self.objects.get(&ih).cloned() {
                        self.dc.palette = pal;
                    }
                }
            }
            EMR_SETPALETTEENTRIES => {
                if let (Some(ih), Some(start), Some(cnt)) = (
                    read_u32_le(body, 0),
                    read_u32_le(body, 4),
                    read_u32_le(body, 8),
                ) && let Some(EmfObject::Palette(pal)) = self.objects.get_mut(&ih)
                {
                    let s = (start as usize).min(256);
                    let n = (cnt as usize).min(256);
                    if pal.entries.len() < s + n {
                        pal.entries.resize(s + n, ColorRef::BLACK);
                    }
                    for i in 0..n {
                        let off = 12 + i * 4;
                        if off + 3 <= body.len() {
                            pal.entries[s + i] =
                                ColorRef::rgb(body[off], body[off + 1], body[off + 2]);
                        }
                    }
                }
            }
            EMR_RESIZEPALETTE => {
                if let (Some(ih), Some(cnt)) = (read_u32_le(body, 0), read_u32_le(body, 4))
                    && let Some(EmfObject::Palette(pal)) = self.objects.get_mut(&ih)
                {
                    pal.entries.resize((cnt as usize).min(256), ColorRef::BLACK);
                }
            }
            EMR_SELECTOBJECT => {
                if let Some(ih) = read_u32_le(body, 0) {
                    if let Some(stock) = resolve_stock_object(ih) {
                        match stock {
                            StockObject::Pen(p) => self.dc.pen = p,
                            StockObject::Brush(b) => self.dc.brush = b,
                            StockObject::Font(f) => self.dc.font = f,
                            StockObject::Palette(pal) => self.dc.palette = pal,
                        }
                    } else if let Some(obj) = self.objects.get(&ih).cloned() {
                        match obj {
                            EmfObject::Pen(p) => self.dc.pen = p,
                            EmfObject::Brush(b) => self.dc.brush = b,
                            EmfObject::Font(f) => self.dc.font = f,
                            EmfObject::Palette(pal) => self.dc.palette = pal,
                        }
                    }
                }
            }
            EMR_DELETEOBJECT => {
                if let Some(ih) = read_u32_le(body, 0) {
                    self.objects.remove(&ih);
                }
            }

            // ================================================================
            // Path Engine
            // ================================================================
            EMR_BEGINPATH => {
                let (cx, cy) = self.map_pt(self.dc.current_pos.0, self.dc.current_pos.1);
                self.path.begin_path((cx, cy));
            }
            EMR_ENDPATH => {
                self.path.end_path();
            }
            EMR_CLOSEFIGURE => {
                if self.path.is_active() {
                    self.path.close_figure();
                }
            }
            EMR_ABORTPATH => {
                self.path.abort_path();
            }
            EMR_FLATTENPATH => {
                self.path.flatten_path(0.5);
            }
            EMR_WIDENPATH => {
                let w = PaintSink::compute_stroke_width(&self.dc.pen, self.stroke_scale());
                self.path.widen_path(w);
            }
            EMR_FILLPATH => {
                if let Some(cmds) = self.path.take_frozen() {
                    let ss = self.stroke_scale();
                    self.sink.emit_path(cmds, &self.dc, ss, true, false);
                }
            }
            EMR_STROKEPATH => {
                if let Some(cmds) = self.path.take_frozen() {
                    let ss = self.stroke_scale();
                    self.sink.emit_path(cmds, &self.dc, ss, false, true);
                }
            }
            EMR_STROKEANDFILLPATH => {
                if let Some(cmds) = self.path.take_frozen() {
                    let ss = self.stroke_scale();
                    self.sink.emit_path(cmds, &self.dc, ss, true, true);
                }
            }
            EMR_SELECTCLIPPATH => {
                let mode = read_u32_le(body, 0)
                    .map(RegionCombineMode::from_u32)
                    .unwrap_or(RegionCombineMode::Copy);
                if let Some(cmds) = self.path.take_frozen() {
                    self.dc
                        .clip
                        .combine_path(cmds, self.dc.poly_fill_mode, mode);
                    self.sink.sync_clip(&self.dc.clip);
                }
            }

            // ================================================================
            // Clipping & Regions
            // ================================================================
            EMR_INTERSECTCLIPRECT => {
                if let Some((l, t, r, b)) = read_rect_i32(body, 0) {
                    let (x0, y0, x1, y1) = self.total_matrix().transform_rect_bounds(l, t, r, b);
                    self.dc.clip.intersect_rect(x0, y0, x1 - x0, y1 - y0);
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            EMR_EXCLUDECLIPRECT => {
                if let Some((l, t, r, b)) = read_rect_i32(body, 0) {
                    let (x0, y0, x1, y1) = self.total_matrix().transform_rect_bounds(l, t, r, b);
                    self.dc.clip.exclude_rect(x0, y0, x1 - x0, y1 - y0);
                }
            }
            EMR_OFFSETCLIPRGN => {
                if let (Some(dx), Some(dy)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    let (vx, vy) = self
                        .total_matrix()
                        .transform_vec(f64::from(dx), f64::from(dy));
                    self.dc.clip.offset(vx, vy);
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            EMR_EXTSELECTCLIPRGN => {
                // body: cbRgnData(0), iMode(4), RgnData[8..]
                let cb = read_u32_le(body, 0).unwrap_or(0) as usize;
                let mode = read_u32_le(body, 4)
                    .map(RegionCombineMode::from_u32)
                    .unwrap_or(RegionCombineMode::Copy);
                if cb == 0 && mode == RegionCombineMode::Copy {
                    // Crucial MS-EMF contract: empty RgnData + RGN_COPY resets clip to unrestricted!
                    self.dc.clip.reset();
                    self.sink.sync_clip(&self.dc.clip);
                } else if cb >= 32
                    && let Some(rgn_bytes) = body.get(8..8 + cb.min(body.len().saturating_sub(8)))
                    && let Some(rgn) = parse_emf_rgndata(rgn_bytes)
                {
                    // RGNDATA rects are in device units
                    let (x0, y0) = self.map_device_pt(rgn.bounds.0, rgn.bounds.1);
                    let (x1, y1) = self.map_device_pt(rgn.bounds.2, rgn.bounds.3);
                    let rx = x0.min(x1);
                    let ry = y0.min(y1);
                    let rw = (x1 - x0).abs();
                    let rh = (y1 - y0).abs();
                    match mode {
                        RegionCombineMode::Copy => self.dc.clip.set_rect(rx, ry, rw, rh),
                        RegionCombineMode::And => self.dc.clip.intersect_rect(rx, ry, rw, rh),
                        RegionCombineMode::Diff => self.dc.clip.exclude_rect(rx, ry, rw, rh),
                        RegionCombineMode::Or => {
                            let mut cmds = Vec::new();
                            for &(l, t, r, b) in &rgn.rects {
                                let (p0x, p0y) = self.map_device_pt(l, t);
                                let (p1x, p1y) = self.map_device_pt(r, b);
                                cmds.extend(rect_to_path(
                                    p0x.min(p1x),
                                    p0y.min(p1y),
                                    (p1x - p0x).abs(),
                                    (p1y - p0y).abs(),
                                ));
                            }
                            self.dc.clip.combine_path(
                                cmds,
                                PolyFillMode::Winding,
                                RegionCombineMode::Or,
                            );
                        }
                        RegionCombineMode::Xor => self.dc.clip.intersect_rect(rx, ry, rw, rh),
                    }
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            EMR_FILLRGN => {
                // body: rclBounds(16), cbRgnData(4), ihBrush(4), RgnData[24..]
                if let (Some(cb), Some(ih_brush)) = (read_u32_le(body, 16), read_u32_le(body, 20))
                    && let Some(rgn_bytes) =
                        body.get(24..24 + (cb as usize).min(body.len().saturating_sub(24)))
                    && let Some(rgn) = parse_emf_rgndata(rgn_bytes)
                {
                    let mut tmp_dc = self.dc.clone();
                    if let Some(StockObject::Brush(b)) = resolve_stock_object(ih_brush) {
                        tmp_dc.brush = b;
                    } else if let Some(EmfObject::Brush(b)) = self.objects.get(&ih_brush).cloned() {
                        tmp_dc.brush = b;
                    }
                    self.paint_emf_rgn(&rgn, &tmp_dc, true, false);
                }
            }
            EMR_FRAMERGN => {
                // body: rclBounds(16), cbRgnData(4), ihBrush(4), szlStroke(8), RgnData[32..]
                if let (Some(cb), Some(ih_brush), Some(sw)) = (
                    read_u32_le(body, 16),
                    read_u32_le(body, 20),
                    read_i32_le(body, 24),
                ) && let Some(rgn_bytes) =
                    body.get(32..32 + (cb as usize).min(body.len().saturating_sub(32)))
                    && let Some(rgn) = parse_emf_rgndata(rgn_bytes)
                {
                    let mut tmp_dc = self.dc.clone();
                    let brush_col = match resolve_stock_object(ih_brush) {
                        Some(StockObject::Brush(GdiBrush::Solid(c))) => Some(c),
                        _ => match self.objects.get(&ih_brush) {
                            Some(EmfObject::Brush(GdiBrush::Solid(c))) => Some(*c),
                            _ => None,
                        },
                    };
                    if let Some(c) = brush_col {
                        tmp_dc.pen = GdiPen::from_gdi_style(
                            0,
                            f64::from(sw.unsigned_abs().max(1)),
                            c,
                            Vec::new(),
                        );
                    }
                    self.paint_emf_rgn(&rgn, &tmp_dc, false, true);
                }
            }
            EMR_PAINTRGN => {
                // body: rclBounds(16), cbRgnData(4), RgnData[20..]
                if let Some(cb) = read_u32_le(body, 16)
                    && let Some(rgn_bytes) =
                        body.get(20..20 + (cb as usize).min(body.len().saturating_sub(20)))
                    && let Some(rgn) = parse_emf_rgndata(rgn_bytes)
                {
                    let tmp_dc = self.dc.clone();
                    self.paint_emf_rgn(&rgn, &tmp_dc, true, false);
                }
            }
            EMR_INVERTRGN => {
                if let Some(cb) = read_u32_le(body, 16)
                    && let Some(rgn_bytes) =
                        body.get(20..20 + (cb as usize).min(body.len().saturating_sub(20)))
                    && let Some(rgn) = parse_emf_rgndata(rgn_bytes)
                {
                    let mut tmp_dc = self.dc.clone();
                    tmp_dc.brush = GdiBrush::Solid(ColorRef::rgb(128, 128, 128));
                    self.paint_emf_rgn(&rgn, &tmp_dc, true, false);
                }
            }

            // ================================================================
            // Vector Drawing Primitives (32-bit & 16-bit)
            // ================================================================
            EMR_MOVETOEX => {
                if let (Some(x), Some(y)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    self.dc.current_pos = (f64::from(x), f64::from(y));
                    if self.path.is_active() {
                        let (mx, my) = self.map_pt(f64::from(x), f64::from(y));
                        self.path.move_to(mx, my);
                    }
                }
            }
            EMR_LINETO => {
                if let (Some(x), Some(y)) = (read_i32_le(body, 0), read_i32_le(body, 4)) {
                    let nx = f64::from(x);
                    let ny = f64::from(y);
                    let (x1, y1) = self.map_pt(self.dc.current_pos.0, self.dc.current_pos.1);
                    let (x2, y2) = self.map_pt(nx, ny);
                    if self.path.is_active() {
                        self.path.line_to(x2, y2);
                    } else {
                        let ss = self.stroke_scale();
                        self.sink.emit_line(x1, y1, x2, y2, &self.dc, ss);
                    }
                    self.dc.current_pos = (nx, ny);
                }
            }
            EMR_RECTANGLE => {
                if let Some((l, t, r, b)) = read_rect_i32(body, 0) {
                    let m = self.total_matrix();
                    if m.m12.abs() < 1e-6 && m.m21.abs() < 1e-6 {
                        let (x0, y0) = m.transform_point(l, t);
                        let (x1, y1) = m.transform_point(r, b);
                        let rx = x0.min(x1);
                        let ry = y0.min(y1);
                        let w = (x1 - x0).abs();
                        let h = (y1 - y0).abs();
                        if self.path.is_active() {
                            self.path.extend_cmds(rect_to_path(rx, ry, w, h));
                        } else {
                            let ss = self.stroke_scale();
                            self.sink.emit_rect(rx, ry, w, h, &self.dc, ss, true, true);
                        }
                    } else {
                        let p0 = m.transform_point(l, t);
                        let p1 = m.transform_point(r, t);
                        let p2 = m.transform_point(r, b);
                        let p3 = m.transform_point(l, b);
                        let cmds = vec![
                            PathCmd::MoveTo { x: p0.0, y: p0.1 },
                            PathCmd::LineTo { x: p1.0, y: p1.1 },
                            PathCmd::LineTo { x: p2.0, y: p2.1 },
                            PathCmd::LineTo { x: p3.0, y: p3.1 },
                            PathCmd::Close,
                        ];
                        self.emit_or_record_path(cmds, true, true);
                    }
                }
            }
            EMR_ROUNDRECT => {
                if let (Some((l, t, r, b)), Some(cw), Some(ch)) = (
                    read_rect_i32(body, 0),
                    read_i32_le(body, 16),
                    read_i32_le(body, 20),
                ) {
                    let (x0, y0) = self.map_pt(l, t);
                    let (x1, y1) = self.map_pt(r, b);
                    let (sx, sy) = self.scale_xy();
                    let cmds = round_rect_to_beziers(
                        x0.min(x1),
                        y0.min(y1),
                        (x1 - x0).abs(),
                        (y1 - y0).abs(),
                        f64::from(cw).abs() * sx * 0.5,
                        f64::from(ch).abs() * sy * 0.5,
                    );
                    self.emit_or_record_path(cmds, true, true);
                }
            }
            EMR_ELLIPSE => {
                if let Some((l, t, r, b)) = read_rect_i32(body, 0) {
                    let m = self.total_matrix();
                    let (x0, y0) = m.transform_point(l, t);
                    let (x1, y1) = m.transform_point(r, b);
                    let cx = (x0 + x1) * 0.5;
                    let cy = (y0 + y1) * 0.5;
                    let rx = (x1 - x0).abs() * 0.5;
                    let ry = (y1 - y0).abs() * 0.5;
                    if self.path.is_active() {
                        self.path.extend_cmds(ellipse_to_beziers(cx, cy, rx, ry));
                    } else if m.m12.abs() < 1e-6 && m.m21.abs() < 1e-6 {
                        let ss = self.stroke_scale();
                        self.sink.emit_ellipse(cx, cy, rx, ry, &self.dc, ss);
                    } else {
                        let local = ellipse_to_beziers(
                            (l + r) * 0.5,
                            (t + b) * 0.5,
                            (r - l).abs() * 0.5,
                            (b - t).abs() * 0.5,
                        );
                        let cmds = transform_path_cmds(&local, m);
                        let ss = self.stroke_scale();
                        self.sink.emit_path(cmds, &self.dc, ss, true, true);
                    }
                }
            }
            EMR_ARC | EMR_ARCTO | EMR_CHORD | EMR_PIE => {
                // body: rclBox(16), ptlStart(8), ptlEnd(8)
                if let (Some((l, t, r, b)), Some(sx), Some(sy), Some(ex), Some(ey)) = (
                    read_rect_i32(body, 0),
                    read_i32_le(body, 16),
                    read_i32_le(body, 20),
                    read_i32_le(body, 24),
                    read_i32_le(body, 28),
                ) {
                    let (x0, y0) = self.map_pt(l, t);
                    let (x1, y1) = self.map_pt(r, b);
                    let start = self.map_pt(f64::from(sx), f64::from(sy));
                    let end = self.map_pt(f64::from(ex), f64::from(ey));
                    let mode = match rtype {
                        EMR_CHORD => ArcMode::Chord,
                        EMR_PIE => ArcMode::Pie,
                        _ => ArcMode::OpenArc,
                    };
                    let connect = rtype == EMR_ARCTO;
                    let (mut cmds, _) = gdi_arc_path(
                        x0,
                        y0,
                        x1,
                        y1,
                        start,
                        end,
                        self.dc.arc_direction,
                        mode,
                        connect,
                    );
                    if connect && !self.path.is_active() {
                        let (cx, cy) = self.map_pt(self.dc.current_pos.0, self.dc.current_pos.1);
                        cmds.insert(0, PathCmd::MoveTo { x: cx, y: cy });
                    }
                    if connect {
                        self.dc.current_pos = (f64::from(ex), f64::from(ey));
                    }
                    let do_fill = matches!(rtype, EMR_CHORD | EMR_PIE);
                    self.emit_or_record_path(cmds, do_fill, true);
                }
            }
            EMR_ANGLEARC => {
                // body: ptlCenter(8), nRadius(u32), eStartAngle(f32), eSweepAngle(f32)
                if let (Some(cx_l), Some(cy_l), Some(rad), Some(start_deg), Some(sweep_deg)) = (
                    read_i32_le(body, 0),
                    read_i32_le(body, 4),
                    read_u32_le(body, 8),
                    read_f32_le(body, 12),
                    read_f32_le(body, 16),
                ) && start_deg.is_finite()
                    && sweep_deg.is_finite()
                {
                    let (cx, cy) = self.map_pt(f64::from(cx_l), f64::from(cy_l));
                    let (sx, sy) = self.scale_xy();
                    let (mut cmds, _) = angle_arc_path(
                        cx,
                        cy,
                        f64::from(rad) * sx,
                        f64::from(rad) * sy,
                        f64::from(start_deg),
                        f64::from(sweep_deg),
                    );
                    if !self.path.is_active() {
                        let (cur_x, cur_y) =
                            self.map_pt(self.dc.current_pos.0, self.dc.current_pos.1);
                        cmds.insert(0, PathCmd::MoveTo { x: cur_x, y: cur_y });
                    }
                    let end_rad = f64::from(start_deg + sweep_deg).to_radians();
                    self.dc.current_pos = (
                        f64::from(cx_l) + f64::from(rad) * end_rad.cos(),
                        f64::from(cy_l) - f64::from(rad) * end_rad.sin(),
                    );
                    self.emit_or_record_path(cmds, false, true);
                }
            }
            EMR_SETPIXELV => {
                if let (Some(x), Some(y), Some(col)) = (
                    read_i32_le(body, 0),
                    read_i32_le(body, 4),
                    read_u32_le(body, 8),
                ) {
                    let (px, py) = self.map_pt(f64::from(x), f64::from(y));
                    let (sx, sy) = self.scale_xy();
                    self.sink.emit_solid_rect(
                        px,
                        py,
                        sx.max(1.0),
                        sy.max(1.0),
                        ColorRef::from_hwp_bgr(col),
                        1.0,
                        &self.dc.clip,
                    );
                }
            }

            // Polygons & Polylines (32-bit & 16-bit)
            EMR_POLYGON | EMR_POLYLINE => {
                let pts = read_points_32(body, 16);
                self.handle_poly_points(&pts, rtype == EMR_POLYGON, false);
            }
            EMR_POLYGON16 | EMR_POLYLINE16 => {
                let pts = read_points_16(body, 16);
                self.handle_poly_points(&pts, rtype == EMR_POLYGON16, false);
            }
            EMR_POLYLINETO => {
                let pts = read_points_32(body, 16);
                self.handle_poly_points(&pts, false, true);
            }
            EMR_POLYLINETO16 => {
                let pts = read_points_16(body, 16);
                self.handle_poly_points(&pts, false, true);
            }
            EMR_POLYPOLYGON | EMR_POLYPOLYLINE => {
                self.handle_polypoly(body, false, rtype == EMR_POLYPOLYGON);
            }
            EMR_POLYPOLYGON16 | EMR_POLYPOLYLINE16 => {
                self.handle_polypoly(body, true, rtype == EMR_POLYPOLYGON16);
            }

            // Cubic Beziers (32-bit & 16-bit)
            EMR_POLYBEZIER => {
                let pts = read_points_32(body, 16);
                self.handle_poly_bezier(&pts, false);
            }
            EMR_POLYBEZIER16 => {
                let pts = read_points_16(body, 16);
                self.handle_poly_bezier(&pts, false);
            }
            EMR_POLYBEZIERTO => {
                let pts = read_points_32(body, 16);
                self.handle_poly_bezier(&pts, true);
            }
            EMR_POLYBEZIERTO16 => {
                let pts = read_points_16(body, 16);
                self.handle_poly_bezier(&pts, true);
            }

            // PolyDraw (32-bit & 16-bit)
            EMR_POLYDRAW => self.handle_polydraw(body, false),
            EMR_POLYDRAW16 => self.handle_polydraw(body, true),

            // ================================================================
            // Text Opcodes
            // ================================================================
            EMR_EXTTEXTOUTA => self.handle_exttextout(rec, body, false),
            EMR_EXTTEXTOUTW => self.handle_exttextout(rec, body, true),
            EMR_POLYTEXTOUTA => self.handle_polytextout(rec, body, false),
            EMR_POLYTEXTOUTW => self.handle_polytextout(rec, body, true),
            EMR_SMALLTEXTOUT => self.handle_smalltextout(body),

            // ================================================================
            // Raster, AlphaBlend, TransparentBlt & GradientFill
            // ================================================================
            EMR_STRETCHDIBITS => self.handle_stretchdibits(rec, body),
            EMR_SETDIBITSTODEVICE => self.handle_setdibitstodevice(rec, body),
            EMR_BITBLT => self.handle_bitblt(rec, body, false),
            EMR_STRETCHBLT => self.handle_bitblt(rec, body, true),
            EMR_MASKBLT => self.handle_maskblt(rec, body),
            EMR_PLGBLT => self.handle_plgblt(rec, body),
            EMR_ALPHABLEND => self.handle_alphablend(rec, body),
            EMR_TRANSPARENTBLT => self.handle_transparentblt(rec, body),
            EMR_GRADIENTFILL => self.handle_gradientfill(body),

            _ => {}
        }
    }

    fn emit_or_record_path(&mut self, cmds: Vec<PathCmd>, do_fill: bool, do_stroke: bool) {
        if cmds.is_empty() {
            return;
        }
        if self.path.is_active() {
            self.path.extend_cmds(cmds);
        } else {
            let ss = self.stroke_scale();
            self.sink.emit_path(cmds, &self.dc, ss, do_fill, do_stroke);
        }
    }

    fn paint_emf_rgn(&mut self, rgn: &GdiRegion, dc: &GdiDcState, do_fill: bool, do_stroke: bool) {
        let ss = self.stroke_scale();
        for &(l, t, r, b) in &rgn.rects {
            let (x0, y0) = self.map_device_pt(l, t);
            let (x1, y1) = self.map_device_pt(r, b);
            self.sink.emit_rect(
                x0.min(x1),
                y0.min(y1),
                (x1 - x0).abs(),
                (y1 - y0).abs(),
                dc,
                ss,
                do_fill,
                do_stroke,
            );
        }
    }

    fn handle_poly_points(&mut self, pts: &[(f64, f64)], closed: bool, from_current: bool) {
        if pts.is_empty() {
            return;
        }
        let mut cmds = Vec::with_capacity(pts.len() + 2);
        if from_current {
            if !self.path.is_active() {
                let (cx, cy) = self.map_pt(self.dc.current_pos.0, self.dc.current_pos.1);
                cmds.push(PathCmd::MoveTo { x: cx, y: cy });
            }
            for &(lx, ly) in pts {
                let (px, py) = self.map_pt(lx, ly);
                cmds.push(PathCmd::LineTo { x: px, y: py });
            }
            if let Some(&last) = pts.last() {
                self.dc.current_pos = last;
            }
        } else {
            for (i, &(lx, ly)) in pts.iter().enumerate() {
                let (px, py) = self.map_pt(lx, ly);
                if i == 0 {
                    cmds.push(PathCmd::MoveTo { x: px, y: py });
                } else {
                    cmds.push(PathCmd::LineTo { x: px, y: py });
                }
            }
            if closed {
                cmds.push(PathCmd::Close);
            }
        }
        self.emit_or_record_path(cmds, closed, true);
    }

    fn handle_polypoly(&mut self, body: &[u8], is_16: bool, closed: bool) {
        // body: rclBounds(16), nPolys(4), cPts(4), aPolyCounts[nPolys], aptl[...]
        let Some(n_polys) = read_u32_le(body, 16).map(|v| v as usize) else {
            return;
        };
        let counts_end = 24usize.saturating_add(n_polys.saturating_mul(4));
        if counts_end > body.len() {
            return;
        }
        let pt_stride = if is_16 { 4usize } else { 8usize };
        let mut pt_off = counts_end;
        let mut all_cmds = Vec::new();
        let mut total_pts = 0usize;

        for p in 0..n_polys {
            let cnt = read_u32_le(body, 24 + p * 4).unwrap_or(0) as usize;
            for i in 0..cnt {
                if pt_off + pt_stride > body.len() || total_pts >= MAX_EMF_VERTICES {
                    break;
                }
                let (lx, ly) = if is_16 {
                    (
                        f64::from(read_i16_le(body, pt_off).unwrap_or(0)),
                        f64::from(read_i16_le(body, pt_off + 2).unwrap_or(0)),
                    )
                } else {
                    (
                        f64::from(read_i32_le(body, pt_off).unwrap_or(0)),
                        f64::from(read_i32_le(body, pt_off + 4).unwrap_or(0)),
                    )
                };
                pt_off += pt_stride;
                total_pts += 1;
                let (px, py) = self.map_pt(lx, ly);
                if i == 0 {
                    all_cmds.push(PathCmd::MoveTo { x: px, y: py });
                } else {
                    all_cmds.push(PathCmd::LineTo { x: px, y: py });
                }
            }
            if closed && cnt > 0 {
                all_cmds.push(PathCmd::Close);
            }
        }
        self.emit_or_record_path(all_cmds, closed, true);
    }

    fn handle_poly_bezier(&mut self, pts: &[(f64, f64)], from_current: bool) {
        let mut cmds = Vec::new();
        if from_current {
            if pts.len() < 3 {
                return;
            }
            if !self.path.is_active() {
                let (cx, cy) = self.map_pt(self.dc.current_pos.0, self.dc.current_pos.1);
                cmds.push(PathCmd::MoveTo { x: cx, y: cy });
            }
            let mut i = 0;
            while i + 2 < pts.len() {
                let c1 = self.map_pt(pts[i].0, pts[i].1);
                let c2 = self.map_pt(pts[i + 1].0, pts[i + 1].1);
                let ep = self.map_pt(pts[i + 2].0, pts[i + 2].1);
                cmds.push(PathCmd::CurveTo {
                    x1: c1.0,
                    y1: c1.1,
                    x2: c2.0,
                    y2: c2.1,
                    x: ep.0,
                    y: ep.1,
                });
                self.dc.current_pos = pts[i + 2];
                i += 3;
            }
        } else {
            if pts.len() < 4 {
                return;
            }
            let p0 = self.map_pt(pts[0].0, pts[0].1);
            cmds.push(PathCmd::MoveTo { x: p0.0, y: p0.1 });
            let mut i = 1;
            while i + 2 < pts.len() {
                let c1 = self.map_pt(pts[i].0, pts[i].1);
                let c2 = self.map_pt(pts[i + 1].0, pts[i + 1].1);
                let ep = self.map_pt(pts[i + 2].0, pts[i + 2].1);
                cmds.push(PathCmd::CurveTo {
                    x1: c1.0,
                    y1: c1.1,
                    x2: c2.0,
                    y2: c2.1,
                    x: ep.0,
                    y: ep.1,
                });
                i += 3;
            }
        }
        self.emit_or_record_path(cmds, false, true);
    }

    fn handle_polydraw(&mut self, body: &[u8], is_16: bool) {
        // body: rclBounds(16), cptl(4), aptl[cptl], abTypes[cptl]
        let Some(count) = read_u32_le(body, 16).map(|v| (v as usize).min(MAX_EMF_VERTICES)) else {
            return;
        };
        let pt_stride = if is_16 { 4usize } else { 8usize };
        let Some(types_off) = 20usize.checked_add(count.saturating_mul(pt_stride)) else {
            return;
        };
        if types_off.saturating_add(count) > body.len() {
            return;
        }
        let mut pts = Vec::with_capacity(count.min(4096));
        for i in 0..count {
            let off = 20 + i * pt_stride;
            let (lx, ly) = if is_16 {
                (
                    f64::from(read_i16_le(body, off).unwrap_or(0)),
                    f64::from(read_i16_le(body, off + 2).unwrap_or(0)),
                )
            } else {
                (
                    f64::from(read_i32_le(body, off).unwrap_or(0)),
                    f64::from(read_i32_le(body, off + 4).unwrap_or(0)),
                )
            };
            pts.push((lx, ly));
        }
        let types = &body[types_off..types_off + count];

        let mut cmds = Vec::new();
        let mut i = 0usize;
        while i < count {
            let t = types[i];
            let base = t & !PT_CLOSEFIGURE;
            let close = (t & PT_CLOSEFIGURE) != 0;
            match base {
                PT_MOVETO => {
                    let (px, py) = self.map_pt(pts[i].0, pts[i].1);
                    cmds.push(PathCmd::MoveTo { x: px, y: py });
                    self.dc.current_pos = pts[i];
                    i += 1;
                }
                PT_LINETO => {
                    let (px, py) = self.map_pt(pts[i].0, pts[i].1);
                    cmds.push(PathCmd::LineTo { x: px, y: py });
                    self.dc.current_pos = pts[i];
                    if close {
                        cmds.push(PathCmd::Close);
                    }
                    i += 1;
                }
                PT_BEZIERTO if i + 2 < count => {
                    let c1 = self.map_pt(pts[i].0, pts[i].1);
                    let c2 = self.map_pt(pts[i + 1].0, pts[i + 1].1);
                    let ep = self.map_pt(pts[i + 2].0, pts[i + 2].1);
                    cmds.push(PathCmd::CurveTo {
                        x1: c1.0,
                        y1: c1.1,
                        x2: c2.0,
                        y2: c2.1,
                        x: ep.0,
                        y: ep.1,
                    });
                    self.dc.current_pos = pts[i + 2];
                    if (types[i + 2] & PT_CLOSEFIGURE) != 0 {
                        cmds.push(PathCmd::Close);
                    }
                    i += 3;
                }
                _ => {
                    i += 1;
                }
            }
        }
        self.emit_or_record_path(cmds, false, true);
    }

    fn handle_exttextout(&mut self, rec: &[u8], body: &[u8], is_wide: bool) {
        // body: rclBounds(0..16), iGraphicsMode(16..20), exScale(20..24), eyScale(24..28),
        // EmrText starts at body[28..]:
        //   ptlReference(28..36), nChars(36..40), offString(40..44),
        //   fOptions(44..48), rcl(48..64), offDx(64..68)
        if body.len() < 68 {
            return;
        }
        self.emit_emr_text(rec, body, 28, is_wide);
    }

    fn handle_polytextout(&mut self, rec: &[u8], body: &[u8], is_wide: bool) {
        // body: rclBounds(0..16), iGraphicsMode(16..20), exScale(20..24), eyScale(24..28),
        // cStrings(28..32), EmrText[cStrings] each 40 bytes starting at body[32..]
        if body.len() < 32 {
            return;
        }
        let c_strings = (read_u32_le(body, 28).unwrap_or(0) as usize).min(256);
        for i in 0..c_strings {
            let off = 32 + i * 40;
            if off + 40 > body.len() {
                break;
            }
            self.emit_emr_text(rec, body, off, is_wide);
        }
    }

    fn emit_emr_text(&mut self, rec: &[u8], body: &[u8], text_off: usize, is_wide: bool) {
        let ref_x = f64::from(read_i32_le(body, text_off).unwrap_or(0));
        let ref_y = f64::from(read_i32_le(body, text_off + 4).unwrap_or(0));
        let n_chars = (read_u32_le(body, text_off + 8).unwrap_or(0) as usize).min(32_768);
        let off_string = read_u32_le(body, text_off + 12).unwrap_or(0) as usize;
        let f_options = read_u32_le(body, text_off + 16).unwrap_or(0);
        let eto_opaque = (f_options & ETO_OPAQUE) != 0;
        let eto_clipped = (f_options & ETO_CLIPPED) != 0;
        let eto_pdy = (f_options & ETO_PDY) != 0;
        let off_dx = read_u32_le(body, text_off + 36).unwrap_or(0) as usize;

        let eto_rect = if (eto_opaque || eto_clipped)
            && let Some((rl, rt, rr, rb)) = read_rect_i32(body, text_off + 20)
        {
            let (x0, y0, x1, y1) = self.total_matrix().transform_rect_bounds(rl, rt, rr, rb);
            Some((x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        };

        let text = if n_chars == 0 {
            String::new()
        } else if is_wide {
            let byte_len = n_chars.saturating_mul(2);
            rec.get(off_string..off_string.saturating_add(byte_len).min(rec.len()))
                .map(|s| decode_utf16le(s, false))
                .unwrap_or_default()
        } else {
            rec.get(off_string..off_string.saturating_add(n_chars).min(rec.len()))
                .map(|s| decode_gdi_bytes(s, self.dc.font.charset))
                .unwrap_or_default()
        };

        let (sx, sy) = self.scale_xy();
        let mut dx_px = Vec::new();
        if off_dx >= 8 && n_chars > 0 {
            let step = if eto_pdy { 8usize } else { 4usize };
            if off_dx.saturating_add(n_chars.saturating_mul(step)) <= rec.len() {
                dx_px.reserve(n_chars);
                for i in 0..n_chars {
                    let d = f64::from(read_i32_le(rec, off_dx + i * step).unwrap_or(0));
                    dx_px.push(d * sx);
                }
            }
        }

        let (lx, ly) = if self.dc.text_align.update_cp() {
            self.dc.current_pos
        } else {
            (ref_x, ref_y)
        };
        let (px, py) = self.map_pt(lx, ly);
        let font_px = self.dc.font.logical_size() * sy;
        let world_rot = self.total_matrix().rotation_deg();
        let adv_px = self.sink.emit_gdi_text(
            px,
            py,
            &text,
            &self.dc,
            font_px,
            world_rot,
            eto_rect,
            eto_opaque,
            eto_clipped,
            (!dx_px.is_empty()).then_some(dx_px.as_slice()),
        );
        if self.dc.text_align.update_cp() && sx > 1e-6 {
            self.dc.current_pos.0 += adv_px / sx;
        }
    }

    fn handle_smalltextout(&mut self, body: &[u8]) {
        // body: x(0), y(4), cChars(8), fuOptions(12), iGraphicsMode(16), exScale(20), eyScale(24),
        // [rclBounds(28..44) if !(fuOptions & ETO_NO_RECT)], text bytes...
        if body.len() < 28 {
            return;
        }
        let x = f64::from(read_i32_le(body, 0).unwrap_or(0));
        let y = f64::from(read_i32_le(body, 4).unwrap_or(0));
        let c_chars = (read_u32_le(body, 8).unwrap_or(0) as usize).min(32_768);
        let fu_opts = read_u32_le(body, 12).unwrap_or(0);
        let no_rect = (fu_opts & ETO_NO_RECT) != 0;
        let small_chars = (fu_opts & ETO_SMALL_CHARS) != 0;
        let str_off = if no_rect { 28usize } else { 44usize };
        if str_off >= body.len() {
            return;
        }
        let text = if small_chars {
            let slice = &body[str_off..str_off.saturating_add(c_chars).min(body.len())];
            decode_gdi_bytes(slice, self.dc.font.charset)
        } else {
            let slice = &body[str_off..str_off.saturating_add(c_chars * 2).min(body.len())];
            decode_utf16le(slice, false)
        };
        let (px, py) = self.map_pt(x, y);
        let (_, sy) = self.scale_xy();
        let font_px = self.dc.font.logical_size() * sy;
        self.sink.emit_gdi_text(
            px,
            py,
            &text,
            &self.dc,
            font_px,
            self.total_matrix().rotation_deg(),
            None,
            false,
            false,
            None,
        );
    }

    fn handle_stretchdibits(&mut self, rec: &[u8], body: &[u8]) {
        // body: rclBounds(0..16), xDest(16), yDest(20), xSrc(24), ySrc(28), cxSrc(32), cySrc(36),
        // offBmiSrc(40), cbBmiSrc(44), offBitsSrc(48), cbBitsSrc(52), iUsageSrc(56), dwRop(60),
        // cxDest(64), cyDest(68)
        if body.len() < 72 {
            return;
        }
        let x_dst = f64::from(read_i32_le(body, 16).unwrap_or(0));
        let y_dst = f64::from(read_i32_le(body, 20).unwrap_or(0));
        let x_src = read_i32_le(body, 24).unwrap_or(0);
        let y_src = read_i32_le(body, 28).unwrap_or(0);
        let cx_src = read_i32_le(body, 32).unwrap_or(0);
        let cy_src = read_i32_le(body, 36).unwrap_or(0);
        let off_bmi = read_u32_le(body, 40).unwrap_or(0);
        let cb_bmi = read_u32_le(body, 44).unwrap_or(0);
        let off_bits = read_u32_le(body, 48).unwrap_or(0);
        let cb_bits = read_u32_le(body, 52).unwrap_or(0);
        let rop = read_u32_le(body, 60).unwrap_or(ROP3_SRCCOPY);
        let cx_dst = f64::from(read_i32_le(body, 64).unwrap_or(0));
        let cy_dst = f64::from(read_i32_le(body, 68).unwrap_or(0));

        let (x0, y0, x1, y1) =
            self.total_matrix()
                .transform_rect_bounds(x_dst, y_dst, x_dst + cx_dst, y_dst + cy_dst);
        if cb_bmi == 0
            || cb_bits == 0
            || matches!(rop, ROP3_BLACKNESS | ROP3_WHITENESS | ROP3_PATCOPY)
        {
            self.emit_rop_rect(x0, y0, x1 - x0, y1 - y0, rop);
            return;
        }
        if let (Some(bmi), Some(bits)) = (
            extract_slice(rec, off_bmi, cb_bmi),
            extract_slice(rec, off_bits, cb_bits),
        ) && let Some(dib) = decode_dib(bmi, bits)
        {
            let cropped = dib.crop(x_src, y_src, cx_src, cy_src);
            self.sink
                .emit_dib_rop3(x0, y0, x1 - x0, y1 - y0, rop, cropped, &self.dc.clip);
        }
    }

    fn handle_setdibitstodevice(&mut self, rec: &[u8], body: &[u8]) {
        // body: rclBounds(0..16), xDest(16), yDest(20), xSrc(24), ySrc(28), cxSrc(32), cySrc(36),
        // offBmiSrc(40), cbBmiSrc(44), offBitsSrc(48), cbBitsSrc(52), iUsageSrc(56), iStartScan(60), cScans(64)
        if body.len() < 68 {
            return;
        }
        let x_dst = f64::from(read_i32_le(body, 16).unwrap_or(0));
        let y_dst = f64::from(read_i32_le(body, 20).unwrap_or(0));
        let x_src = read_i32_le(body, 24).unwrap_or(0);
        let y_src = read_i32_le(body, 28).unwrap_or(0);
        let cx_src = read_i32_le(body, 32).unwrap_or(0);
        let cy_src = read_i32_le(body, 36).unwrap_or(0);
        let off_bmi = read_u32_le(body, 40).unwrap_or(0);
        let cb_bmi = read_u32_le(body, 44).unwrap_or(0);
        let off_bits = read_u32_le(body, 48).unwrap_or(0);
        let cb_bits = read_u32_le(body, 52).unwrap_or(0);

        if let (Some(bmi), Some(bits)) = (
            extract_slice(rec, off_bmi, cb_bmi),
            extract_slice(rec, off_bits, cb_bits),
        ) && let Some(dib) = decode_dib(bmi, bits)
        {
            let cropped = dib.crop(x_src, y_src, cx_src, cy_src);
            let w = if cx_src > 0 {
                f64::from(cx_src)
            } else {
                f64::from(cropped.width)
            };
            let h = if cy_src > 0 {
                f64::from(cy_src)
            } else {
                f64::from(cropped.height)
            };
            let (x0, y0, x1, y1) =
                self.total_matrix()
                    .transform_rect_bounds(x_dst, y_dst, x_dst + w, y_dst + h);
            self.sink
                .emit_decoded_dib_direct(x0, y0, x1 - x0, y1 - y0, &cropped, &self.dc.clip);
        }
    }

    fn handle_bitblt(&mut self, rec: &[u8], body: &[u8], is_stretch: bool) {
        // EMR_BITBLT (min body 92) / EMR_STRETCHBLT (min body 100):
        // rclBounds(0..16), xDest(16), yDest(20), cxDest(24), cyDest(28), dwRop(32),
        // xSrc(36), ySrc(40), xformSrc(44..68), crBkColorSrc(68), iUsageSrc(72),
        // offBmiSrc(76), cbBmiSrc(80), offBitsSrc(84), cbBitsSrc(88),
        // [cxSrc(92), cySrc(96) for STRETCHBLT]
        let min_len = if is_stretch { 100 } else { 92 };
        if body.len() < min_len {
            return;
        }
        let x_dst = f64::from(read_i32_le(body, 16).unwrap_or(0));
        let y_dst = f64::from(read_i32_le(body, 20).unwrap_or(0));
        let cx_dst = f64::from(read_i32_le(body, 24).unwrap_or(0));
        let cy_dst = f64::from(read_i32_le(body, 28).unwrap_or(0));
        let rop = read_u32_le(body, 32).unwrap_or(ROP3_SRCCOPY);
        let x_src = read_i32_le(body, 36).unwrap_or(0);
        let y_src = read_i32_le(body, 40).unwrap_or(0);
        let off_bmi = read_u32_le(body, 76).unwrap_or(0);
        let cb_bmi = read_u32_le(body, 80).unwrap_or(0);
        let off_bits = read_u32_le(body, 84).unwrap_or(0);
        let cb_bits = read_u32_le(body, 88).unwrap_or(0);
        let (cx_src, cy_src) = if is_stretch {
            (
                read_i32_le(body, 92).unwrap_or(0),
                read_i32_le(body, 96).unwrap_or(0),
            )
        } else {
            (cx_dst.abs() as i32, cy_dst.abs() as i32)
        };

        let (x0, y0, x1, y1) =
            self.total_matrix()
                .transform_rect_bounds(x_dst, y_dst, x_dst + cx_dst, y_dst + cy_dst);

        if cb_bmi == 0
            || cb_bits == 0
            || matches!(rop, ROP3_BLACKNESS | ROP3_WHITENESS | ROP3_PATCOPY)
        {
            self.emit_rop_rect(x0, y0, x1 - x0, y1 - y0, rop);
            return;
        }
        if let (Some(bmi), Some(bits)) = (
            extract_slice(rec, off_bmi, cb_bmi),
            extract_slice(rec, off_bits, cb_bits),
        ) && let Some(dib) = decode_dib(bmi, bits)
        {
            let cropped = dib.crop(x_src, y_src, cx_src, cy_src);
            self.sink
                .emit_dib_rop3(x0, y0, x1 - x0, y1 - y0, rop, cropped, &self.dc.clip);
        }
    }

    fn handle_maskblt(&mut self, rec: &[u8], body: &[u8]) {
        // EMR_MASKBLT: rclBounds(0..16), xDest(16), yDest(20), cxDest(24), cyDest(28), dwRop(32),
        // xSrc(36), ySrc(40), xformSrc(44..68), crBkColorSrc(68), iUsageSrc(72),
        // offBmiSrc(76), cbBmiSrc(80), offBitsSrc(84), cbBitsSrc(88),
        // xMask(92), yMask(96), iUsageMask(100), offBmiMask(104), cbBmiMask(108), offBitsMask(112), cbBitsMask(116)
        if body.len() < 120 {
            return;
        }
        let x_dst = f64::from(read_i32_le(body, 16).unwrap_or(0));
        let y_dst = f64::from(read_i32_le(body, 20).unwrap_or(0));
        let cx_dst = f64::from(read_i32_le(body, 24).unwrap_or(0));
        let cy_dst = f64::from(read_i32_le(body, 28).unwrap_or(0));
        let off_bmi = read_u32_le(body, 76).unwrap_or(0);
        let cb_bmi = read_u32_le(body, 80).unwrap_or(0);
        let off_bits = read_u32_le(body, 84).unwrap_or(0);
        let cb_bits = read_u32_le(body, 88).unwrap_or(0);
        let off_mbmi = read_u32_le(body, 104).unwrap_or(0);
        let cb_mbmi = read_u32_le(body, 108).unwrap_or(0);
        let off_mbits = read_u32_le(body, 112).unwrap_or(0);
        let cb_mbits = read_u32_le(body, 116).unwrap_or(0);

        if let (Some(bmi), Some(bits)) = (
            extract_slice(rec, off_bmi, cb_bmi),
            extract_slice(rec, off_bits, cb_bits),
        ) && let Some(src_dib) = decode_dib(bmi, bits)
        {
            let final_dib = if let (Some(mbmi), Some(mbits)) = (
                extract_slice(rec, off_mbmi, cb_mbmi),
                extract_slice(rec, off_mbits, cb_mbits),
            ) && let Some(mask_dib) = decode_dib(mbmi, mbits)
            {
                crate::emf::dib::compose_mask_and_foreground(&mask_dib, &src_dib)
            } else {
                src_dib
            };
            let (x0, y0, x1, y1) = self.total_matrix().transform_rect_bounds(
                x_dst,
                y_dst,
                x_dst + cx_dst,
                y_dst + cy_dst,
            );
            self.sink
                .emit_decoded_dib_direct(x0, y0, x1 - x0, y1 - y0, &final_dib, &self.dc.clip);
        }
    }

    fn handle_plgblt(&mut self, rec: &[u8], body: &[u8]) {
        // EMR_PLGBLT: rclBounds(0..16), aptlDest[3](16..40), xSrc(40), ySrc(44), cxSrc(48), cySrc(52),
        // xformSrc(56..80), crBkColorSrc(80), iUsageSrc(84), offBmiSrc(88), cbBmiSrc(92), offBitsSrc(96), cbBitsSrc(100)
        if body.len() < 104 {
            return;
        }
        let p0 = self.map_pt(
            f64::from(read_i32_le(body, 16).unwrap_or(0)),
            f64::from(read_i32_le(body, 20).unwrap_or(0)),
        );
        let p1 = self.map_pt(
            f64::from(read_i32_le(body, 24).unwrap_or(0)),
            f64::from(read_i32_le(body, 28).unwrap_or(0)),
        );
        let p2 = self.map_pt(
            f64::from(read_i32_le(body, 32).unwrap_or(0)),
            f64::from(read_i32_le(body, 36).unwrap_or(0)),
        );
        let p3 = (p1.0 + p2.0 - p0.0, p1.1 + p2.1 - p0.1);
        let min_x = p0.0.min(p1.0).min(p2.0).min(p3.0);
        let max_x = p0.0.max(p1.0).max(p2.0).max(p3.0);
        let min_y = p0.1.min(p1.1).min(p2.1).min(p3.1);
        let max_y = p0.1.max(p1.1).max(p2.1).max(p3.1);

        let off_bmi = read_u32_le(body, 88).unwrap_or(0);
        let cb_bmi = read_u32_le(body, 92).unwrap_or(0);
        let off_bits = read_u32_le(body, 96).unwrap_or(0);
        let cb_bits = read_u32_le(body, 100).unwrap_or(0);
        if let (Some(bmi), Some(bits)) = (
            extract_slice(rec, off_bmi, cb_bmi),
            extract_slice(rec, off_bits, cb_bits),
        ) && let Some(dib) = decode_dib(bmi, bits)
        {
            self.sink.emit_decoded_dib_direct(
                min_x,
                min_y,
                max_x - min_x,
                max_y - min_y,
                &dib,
                &self.dc.clip,
            );
        }
    }

    fn handle_alphablend(&mut self, rec: &[u8], body: &[u8]) {
        // EMR_ALPHABLEND (min body 100):
        // rclBounds(0..16), xDest(16), yDest(20), cxDest(24), cyDest(28),
        // dwRop/BlendFunction(32..36: BlendOp(32), BlendFlags(33), SrcConstAlpha(34), AlphaFormat(35)),
        // xSrc(36), ySrc(40), xformSrc(44..68), crBkColorSrc(68), iUsageSrc(72),
        // offBmiSrc(76), cbBmiSrc(80), offBitsSrc(84), cbBitsSrc(88), cxSrc(92), cySrc(96)
        if body.len() < 100 {
            return;
        }
        let x_dst = f64::from(read_i32_le(body, 16).unwrap_or(0));
        let y_dst = f64::from(read_i32_le(body, 20).unwrap_or(0));
        let cx_dst = f64::from(read_i32_le(body, 24).unwrap_or(0));
        let cy_dst = f64::from(read_i32_le(body, 28).unwrap_or(0));
        let src_const_alpha = body[34];
        let alpha_format = body[35];
        let x_src = read_i32_le(body, 36).unwrap_or(0);
        let y_src = read_i32_le(body, 40).unwrap_or(0);
        let off_bmi = read_u32_le(body, 76).unwrap_or(0);
        let cb_bmi = read_u32_le(body, 80).unwrap_or(0);
        let off_bits = read_u32_le(body, 84).unwrap_or(0);
        let cb_bits = read_u32_le(body, 88).unwrap_or(0);
        let cx_src = read_i32_le(body, 92).unwrap_or(0);
        let cy_src = read_i32_le(body, 96).unwrap_or(0);

        if let (Some(bmi), Some(bits)) = (
            extract_slice(rec, off_bmi, cb_bmi),
            extract_slice(rec, off_bits, cb_bits),
        ) && let Some(dib) = decode_dib(bmi, bits)
        {
            let mut cropped = dib.crop(x_src, y_src, cx_src, cy_src);
            cropped.apply_alpha_blend(src_const_alpha, (alpha_format & 0x01) != 0);
            let (x0, y0, x1, y1) = self.total_matrix().transform_rect_bounds(
                x_dst,
                y_dst,
                x_dst + cx_dst,
                y_dst + cy_dst,
            );
            self.sink
                .emit_decoded_dib_direct(x0, y0, x1 - x0, y1 - y0, &cropped, &self.dc.clip);
        }
    }

    fn handle_transparentblt(&mut self, rec: &[u8], body: &[u8]) {
        // Same layout as EMR_ALPHABLEND except bytes 32..36 store dwColor (COLORREF key)
        if body.len() < 100 {
            return;
        }
        let x_dst = f64::from(read_i32_le(body, 16).unwrap_or(0));
        let y_dst = f64::from(read_i32_le(body, 20).unwrap_or(0));
        let cx_dst = f64::from(read_i32_le(body, 24).unwrap_or(0));
        let cy_dst = f64::from(read_i32_le(body, 28).unwrap_or(0));
        let key_color = ColorRef::from_hwp_bgr(read_u32_le(body, 32).unwrap_or(0));
        let x_src = read_i32_le(body, 36).unwrap_or(0);
        let y_src = read_i32_le(body, 40).unwrap_or(0);
        let off_bmi = read_u32_le(body, 76).unwrap_or(0);
        let cb_bmi = read_u32_le(body, 80).unwrap_or(0);
        let off_bits = read_u32_le(body, 84).unwrap_or(0);
        let cb_bits = read_u32_le(body, 88).unwrap_or(0);
        let cx_src = read_i32_le(body, 92).unwrap_or(0);
        let cy_src = read_i32_le(body, 96).unwrap_or(0);

        if let (Some(bmi), Some(bits)) = (
            extract_slice(rec, off_bmi, cb_bmi),
            extract_slice(rec, off_bits, cb_bits),
        ) && let Some(dib) = decode_dib(bmi, bits)
        {
            let mut cropped = dib.crop(x_src, y_src, cx_src, cy_src);
            cropped.apply_color_key(key_color);
            let (x0, y0, x1, y1) = self.total_matrix().transform_rect_bounds(
                x_dst,
                y_dst,
                x_dst + cx_dst,
                y_dst + cy_dst,
            );
            self.sink
                .emit_decoded_dib_direct(x0, y0, x1 - x0, y1 - y0, &cropped, &self.dc.clip);
        }
    }

    fn handle_gradientfill(&mut self, body: &[u8]) {
        // body: rclBounds(0..16), nVer(16), nTri(20), ulMode(24),
        // Ver[nVer] (each 16 bytes: x:i32, y:i32, R:u16, G:u16, B:u16, A:u16),
        // Mesh[nTri] (8 bytes for RECT_H/V: UpperLeft:u32, LowerRight:u32; 12 bytes for TRIANGLE: V1,V2,V3:u32)
        if body.len() < 28 {
            return;
        }
        let n_ver = (read_u32_le(body, 16).unwrap_or(0) as usize).min(4096);
        let n_tri = (read_u32_le(body, 20).unwrap_or(0) as usize).min(4096);
        let ul_mode = read_u32_le(body, 24).unwrap_or(0);

        let Some(ver_bytes) = n_ver.checked_mul(16) else {
            return;
        };
        let mesh_off = 28usize.saturating_add(ver_bytes);
        if mesh_off > body.len() {
            return;
        }

        let mut verts = Vec::with_capacity(n_ver);
        for i in 0..n_ver {
            let o = 28 + i * 16;
            let x = f64::from(read_i32_le(body, o).unwrap_or(0));
            let y = f64::from(read_i32_le(body, o + 4).unwrap_or(0));
            let r = (read_u16_le(body, o + 8).unwrap_or(0) >> 8) as u8;
            let g = (read_u16_le(body, o + 10).unwrap_or(0) >> 8) as u8;
            let b = (read_u16_le(body, o + 12).unwrap_or(0) >> 8) as u8;
            let a_raw = read_u16_le(body, o + 14).unwrap_or(0);
            let alpha = if a_raw == 0 {
                1.0
            } else {
                f64::from(a_raw) / 65535.0
            };
            verts.push((self.map_pt(x, y), ColorRef::rgb(r, g, b), alpha));
        }

        match ul_mode {
            GRADIENT_FILL_RECT_H | GRADIENT_FILL_RECT_V => {
                for i in 0..n_tri {
                    let o = mesh_off + i * 8;
                    if o + 8 > body.len() {
                        break;
                    }
                    let ul = read_u32_le(body, o).unwrap_or(0) as usize;
                    let lr = read_u32_le(body, o + 4).unwrap_or(0) as usize;
                    if let (Some(&(p0, c0, a0)), Some(&(p1, c1, a1))) =
                        (verts.get(ul), verts.get(lr))
                    {
                        let rx = p0.0.min(p1.0);
                        let ry = p0.1.min(p1.1);
                        let rw = (p1.0 - p0.0).abs();
                        let rh = (p1.1 - p0.1).abs();
                        let (gx1, gy1, gx2, gy2) = if ul_mode == GRADIENT_FILL_RECT_H {
                            (p0.0, ry, p1.0, ry)
                        } else {
                            (rx, p0.1, rx, p1.1)
                        };
                        self.sink.emit_linear_gradient_rect(
                            rx,
                            ry,
                            rw,
                            rh,
                            gx1,
                            gy1,
                            gx2,
                            gy2,
                            vec![(0.0, c0, a0), (1.0, c1, a1)],
                            &self.dc.clip,
                        );
                    }
                }
            }
            GRADIENT_FILL_TRIANGLE => {
                for i in 0..n_tri {
                    let o = mesh_off + i * 12;
                    if o + 12 > body.len() {
                        break;
                    }
                    let i0 = read_u32_le(body, o).unwrap_or(0) as usize;
                    let i1 = read_u32_le(body, o + 4).unwrap_or(0) as usize;
                    let i2 = read_u32_le(body, o + 8).unwrap_or(0) as usize;
                    if let (Some(&(p0, c0, a0)), Some(&(p1, c1, a1)), Some(&(p2, c2, a2))) =
                        (verts.get(i0), verts.get(i1), verts.get(i2))
                    {
                        let cmds = vec![
                            PathCmd::MoveTo { x: p0.0, y: p0.1 },
                            PathCmd::LineTo { x: p1.0, y: p1.1 },
                            PathCmd::LineTo { x: p2.0, y: p2.1 },
                            PathCmd::Close,
                        ];
                        // Linear gradient approximation from vertex 0 to midpoint of 1..2
                        let mid_x = (p1.0 + p2.0) * 0.5;
                        let mid_y = (p1.1 + p2.1) * 0.5;
                        let mid_c = ColorRef::rgb(
                            ((u16::from(c1.r) + u16::from(c2.r)) / 2) as u8,
                            ((u16::from(c1.g) + u16::from(c2.g)) / 2) as u8,
                            ((u16::from(c1.b) + u16::from(c2.b)) / 2) as u8,
                        );
                        let fill = SceneFill::LinearGradient {
                            x1: p0.0,
                            y1: p0.1,
                            x2: mid_x,
                            y2: mid_y,
                            stops: vec![(0.0, c0, a0), (1.0, mid_c, (a1 + a2) * 0.5)],
                        };
                        self.sink.emit_styled_path(
                            cmds,
                            Some(fill),
                            PolyFillMode::Winding,
                            None,
                            &self.dc.clip,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn emit_rop_rect(&mut self, x: f64, y: f64, w: f64, h: f64, rop: u32) {
        let ss = self.stroke_scale();
        match rop {
            ROP3_BLACKNESS => {
                self.sink
                    .emit_solid_rect(x, y, w, h, ColorRef::BLACK, 1.0, &self.dc.clip);
            }
            ROP3_WHITENESS => {
                self.sink
                    .emit_solid_rect(x, y, w, h, ColorRef::WHITE, 1.0, &self.dc.clip);
            }
            ROP3_PATCOPY => {
                self.sink.emit_rect(x, y, w, h, &self.dc, ss, true, false);
            }
            _ => {}
        }
    }
}

// ============================================================================
// Parsing Helpers
// ============================================================================

fn extract_slice(rec: &[u8], off: u32, len: u32) -> Option<&[u8]> {
    if len == 0 {
        return None;
    }
    let start = off as usize;
    let end = start.checked_add(len as usize)?;
    rec.get(start..end)
}

fn read_rect_i32(b: &[u8], off: usize) -> Option<(f64, f64, f64, f64)> {
    Some((
        f64::from(read_i32_le(b, off)?),
        f64::from(read_i32_le(b, off + 4)?),
        f64::from(read_i32_le(b, off + 8)?),
        f64::from(read_i32_le(b, off + 12)?),
    ))
}

fn read_xform(b: &[u8], off: usize) -> Option<Matrix2D> {
    Matrix2D::from_xform(
        read_f32_le(b, off)?,
        read_f32_le(b, off + 4)?,
        read_f32_le(b, off + 8)?,
        read_f32_le(b, off + 12)?,
        read_f32_le(b, off + 16)?,
        read_f32_le(b, off + 20)?,
    )
}

fn read_points_32(body: &[u8], count_off: usize) -> Vec<(f64, f64)> {
    let Some(cnt) = read_u32_le(body, count_off).map(|v| (v as usize).min(MAX_EMF_VERTICES)) else {
        return Vec::new();
    };
    let start = count_off + 4;
    let max_fit = body.len().saturating_sub(start) / 8;
    let actual = cnt.min(max_fit);
    let mut pts = Vec::with_capacity(actual);
    for i in 0..actual {
        let o = start + i * 8;
        pts.push((
            f64::from(read_i32_le(body, o).unwrap_or(0)),
            f64::from(read_i32_le(body, o + 4).unwrap_or(0)),
        ));
    }
    pts
}

fn read_points_16(body: &[u8], count_off: usize) -> Vec<(f64, f64)> {
    let Some(cnt) = read_u32_le(body, count_off).map(|v| (v as usize).min(MAX_EMF_VERTICES)) else {
        return Vec::new();
    };
    let start = count_off + 4;
    let max_fit = body.len().saturating_sub(start) / 4;
    let actual = cnt.min(max_fit);
    let mut pts = Vec::with_capacity(actual);
    for i in 0..actual {
        let o = start + i * 4;
        pts.push((
            f64::from(read_i16_le(body, o).unwrap_or(0)),
            f64::from(read_i16_le(body, o + 2).unwrap_or(0)),
        ));
    }
    pts
}

fn parse_emf_rgndata(data: &[u8]) -> Option<GdiRegion> {
    // RGNDATAHEADER: dwSize(0), iType(4), nCount(8), nRgnSize(12), rcBound(16..32), RectL[nCount] at 32..
    if data.len() < 32 {
        return None;
    }
    let n_count = (read_u32_le(data, 8)? as usize).min(4096);
    let bounds = read_rect_i32(data, 16)?;
    let mut rects = Vec::new();
    for i in 0..n_count {
        let o = 32 + i * 16;
        if let Some(r) = read_rect_i32(data, o) {
            rects.push(r);
        } else {
            break;
        }
    }
    if rects.is_empty() {
        Some(GdiRegion::from_rect(bounds.0, bounds.1, bounds.2, bounds.3))
    } else {
        Some(GdiRegion { bounds, rects })
    }
}

fn transform_path_cmds(cmds: &[PathCmd], m: Matrix2D) -> Vec<PathCmd> {
    cmds.iter()
        .map(|&cmd| match cmd {
            PathCmd::MoveTo { x, y } => {
                let (nx, ny) = m.transform_point(x, y);
                PathCmd::MoveTo { x: nx, y: ny }
            }
            PathCmd::LineTo { x, y } => {
                let (nx, ny) = m.transform_point(x, y);
                PathCmd::LineTo { x: nx, y: ny }
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                let (nx1, ny1) = m.transform_point(x1, y1);
                let (nx, ny) = m.transform_point(x, y);
                PathCmd::QuadTo {
                    x1: nx1,
                    y1: ny1,
                    x: nx,
                    y: ny,
                }
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let (nx1, ny1) = m.transform_point(x1, y1);
                let (nx2, ny2) = m.transform_point(x2, y2);
                let (nx, ny) = m.transform_point(x, y);
                PathCmd::CurveTo {
                    x1: nx1,
                    y1: ny1,
                    x2: nx2,
                    y2: ny2,
                    x: nx,
                    y: ny,
                }
            }
            PathCmd::Close => PathCmd::Close,
        })
        .collect()
}
