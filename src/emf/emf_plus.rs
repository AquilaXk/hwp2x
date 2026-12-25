//! Clean-room MS-EMF+ (`[MS-EMFPLUS]`) comment-stream graphics engine.
//!
//! Parses `"EMF+"` (`0x2B464D45`) sub-records strictly on valid 4-byte-aligned EMF `EMR_COMMENT`
//! record boundaries. Implements fail-closed `GetDC` dual-mode safety so any interleaved GDI
//! drawing cleanly falls back to standard GDI EMF playback.

use crate::emf::dib::{DecodedDib, decode_dib_contiguous};
use crate::emf::emf_parser::{
    EMR_ALPHABLEND, EMR_ANGLEARC, EMR_ARC, EMR_ARCTO, EMR_BITBLT, EMR_CHORD, EMR_COMMENT,
    EMR_ELLIPSE, EMR_EOF, EMR_EXTTEXTOUTA, EMR_EXTTEXTOUTW, EMR_FILLPATH, EMR_FILLRGN,
    EMR_FRAMERGN, EMR_GRADIENTFILL, EMR_LINETO, EMR_MASKBLT, EMR_PAINTRGN, EMR_PIE, EMR_PLGBLT,
    EMR_POLYBEZIER, EMR_POLYBEZIER16, EMR_POLYBEZIERTO, EMR_POLYBEZIERTO16, EMR_POLYDRAW,
    EMR_POLYDRAW16, EMR_POLYGON, EMR_POLYGON16, EMR_POLYLINE, EMR_POLYLINE16, EMR_POLYLINETO,
    EMR_POLYLINETO16, EMR_POLYPOLYGON, EMR_POLYPOLYGON16, EMR_POLYPOLYLINE, EMR_POLYPOLYLINE16,
    EMR_POLYTEXTOUTA, EMR_POLYTEXTOUTW, EMR_RECTANGLE, EMR_ROUNDRECT, EMR_SETDIBITSTODEVICE,
    EMR_SETPIXELV, EMR_SMALLTEXTOUT, EMR_STRETCHBLT, EMR_STRETCHDIBITS, EMR_STROKEANDFILLPATH,
    EMR_STROKEPATH, EMR_TRANSPARENTBLT, MAX_RECURSION_DEPTH, parse_emf_header_frame,
    parse_emf_to_scene_with_depth,
};
use crate::emf::gdi::{
    GdiClipState, LineCap, LineJoin, Matrix2D, PolyFillMode, RegionCombineMode, decode_utf16le,
    path_bounding_box, read_f32_le, read_i16_le, read_i32_le, read_u16_le, read_u32_le,
};
use crate::emf::path::{
    arc_to_beziers, cardinal_spline_to_beziers, ellipse_to_beziers, rect_to_path,
};
use crate::emf::render::{
    MAX_IMAGE_BYTES, MetafileScene, PaintSink, SceneFill, SceneStroke, estimate_text_width_px,
};
use crate::emf::wmf;
use crate::paint::{HatchStyle, PathCmd};
use crate::units::ColorRef;
use base64::Engine as _;

/// `"EMF+"` little-endian signature (`0x2B464D45`).
pub const EMFPLUS_SIGNATURE: u32 = 0x2B46_4D45;

// Resource budgets
const MAX_EMFPLUS_RECORDS: usize = 65_536;
const MAX_EMFPLUS_POINTS: usize = 262_144;
const MAX_SAVE_STACK: usize = 256;
const MAX_REGION_DEPTH: usize = 32;
const MAX_CONTINUATION_BYTES: usize = 16 * 1024 * 1024;
const EMFPLUS_OBJECT_SLOTS: usize = 64;

// EMF+ Record Types
pub const EMFPLUS_HEADER: u16 = 0x4001;
pub const EMFPLUS_EOF: u16 = 0x4002;
pub const EMFPLUS_COMMENT: u16 = 0x4003;
pub const EMFPLUS_GETDC: u16 = 0x4004;
pub const EMFPLUS_OBJECT: u16 = 0x4008;
pub const EMFPLUS_CLEAR: u16 = 0x4009;
pub const EMFPLUS_FILLRECTS: u16 = 0x400A;
pub const EMFPLUS_DRAWRECTS: u16 = 0x400B;
pub const EMFPLUS_FILLPOLYGON: u16 = 0x400C;
pub const EMFPLUS_DRAWLINES: u16 = 0x400D;
pub const EMFPLUS_FILLELLIPSE: u16 = 0x400E;
pub const EMFPLUS_DRAWELLIPSE: u16 = 0x400F;
pub const EMFPLUS_FILLPIE: u16 = 0x4010;
pub const EMFPLUS_DRAWPIE: u16 = 0x4011;
pub const EMFPLUS_DRAWARC: u16 = 0x4012;
pub const EMFPLUS_FILLREGION: u16 = 0x4013;
pub const EMFPLUS_FILLPATH: u16 = 0x4014;
pub const EMFPLUS_DRAWPATH: u16 = 0x4015;
pub const EMFPLUS_FILLCLOSEDCURVE: u16 = 0x4016;
pub const EMFPLUS_DRAWCLOSEDCURVE: u16 = 0x4017;
pub const EMFPLUS_DRAWCURVE: u16 = 0x4018;
pub const EMFPLUS_DRAWBEZIERS: u16 = 0x4019;
pub const EMFPLUS_DRAWIMAGE: u16 = 0x401A;
pub const EMFPLUS_DRAWIMAGEPOINTS: u16 = 0x401B;
pub const EMFPLUS_DRAWSTRING: u16 = 0x401C;
pub const EMFPLUS_SETRENDERINGORIGIN: u16 = 0x401D;
pub const EMFPLUS_SETANTIALIASMODE: u16 = 0x401E;
pub const EMFPLUS_SETTEXTRENDERINGHINT: u16 = 0x401F;
pub const EMFPLUS_SETTEXTCONTRAST: u16 = 0x4020;
pub const EMFPLUS_SETINTERPOLATIONMODE: u16 = 0x4021;
pub const EMFPLUS_SETPIXELOFFSETMODE: u16 = 0x4022;
pub const EMFPLUS_SETCOMPOSITINGMODE: u16 = 0x4023;
pub const EMFPLUS_SETCOMPOSITINGQUALITY: u16 = 0x4024;
pub const EMFPLUS_SAVE: u16 = 0x4025;
pub const EMFPLUS_RESTORE: u16 = 0x4026;
pub const EMFPLUS_BEGINCONTAINER: u16 = 0x4027;
pub const EMFPLUS_BEGINCONTAINERNOPARAMS: u16 = 0x4028;
pub const EMFPLUS_ENDCONTAINER: u16 = 0x4029;
pub const EMFPLUS_SETWORLDTRANSFORM: u16 = 0x402A;
pub const EMFPLUS_RESETWORLDTRANSFORM: u16 = 0x402B;
pub const EMFPLUS_MULTIPLYWORLDTRANSFORM: u16 = 0x402C;
pub const EMFPLUS_TRANSLATEWORLDTRANSFORM: u16 = 0x402D;
pub const EMFPLUS_SCALEWORLDTRANSFORM: u16 = 0x402E;
pub const EMFPLUS_ROTATEWORLDTRANSFORM: u16 = 0x402F;
pub const EMFPLUS_SETPAGETRANSFORM: u16 = 0x4030;
pub const EMFPLUS_RESETCLIP: u16 = 0x4031;
pub const EMFPLUS_SETCLIPRECT: u16 = 0x4032;
pub const EMFPLUS_SETCLIPPATH: u16 = 0x4033;
pub const EMFPLUS_SETCLIPREGION: u16 = 0x4034;
pub const EMFPLUS_OFFSETCLIP: u16 = 0x4035;
pub const EMFPLUS_DRAWDRIVERSTRING: u16 = 0x4036;

// EMF+ Object Types
const OBJ_BRUSH: u8 = 1;
const OBJ_PEN: u8 = 2;
const OBJ_PATH: u8 = 3;
const OBJ_REGION: u8 = 4;
const OBJ_IMAGE: u8 = 5;
const OBJ_FONT: u8 = 6;
const OBJ_STRINGFORMAT: u8 = 7;
const OBJ_IMAGEATTRIBUTES: u8 = 8;

/// Attempt complete EMF+ playback on an EMF byte stream.
/// Returns `None` if no valid EMF+ stream is present, if `GetDC` interleaves GDI drawing,
/// or if an unsupported EMF+ drawing record requires failing closed to GDI EMF playback.
pub fn try_parse_emf_plus(
    emf_bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
    recursion_depth: u8,
) -> Option<MetafileScene> {
    if recursion_depth > MAX_RECURSION_DEPTH || emf_bytes.len() < 88 {
        return None;
    }

    let frame = parse_emf_header_frame(emf_bytes).ok()?;
    let sx = dest_w / frame.width.max(1.0);
    let sy = dest_h / frame.height.max(1.0);
    let base_matrix = Matrix2D::new(
        sx,
        0.0,
        0.0,
        sy,
        dest_x - frame.left * sx,
        dest_y - frame.top * sy,
    );

    let mut player =
        EmfPlusPlayer::new(dest_x, dest_y, dest_w, dest_h, base_matrix, recursion_depth);
    let mut gdi_dc_active = false;
    let mut pos = 0usize;
    let mut emf_records = 0usize;

    while pos + 8 <= emf_bytes.len() && emf_records < MAX_EMFPLUS_RECORDS * 2 {
        emf_records += 1;
        let rtype = read_u32_le(emf_bytes, pos)?;
        let rsize = read_u32_le(emf_bytes, pos + 4)? as usize;
        if rsize < 8 || !rsize.is_multiple_of(4) {
            break;
        }
        let end = pos.checked_add(rsize)?;
        if end > emf_bytes.len() {
            break;
        }
        let body = &emf_bytes[pos + 8..end];

        if rtype == EMR_EOF {
            break;
        }

        if rtype == EMR_COMMENT && body.len() >= 8 {
            let cb_data = read_u32_le(body, 0)? as usize;
            let data = body.get(4..4 + cb_data.min(body.len().saturating_sub(4)))?;
            if data.len() >= 4 && read_u32_le(data, 0) == Some(EMFPLUS_SIGNATURE) {
                gdi_dc_active = false;
                if !player.process_comment_chunk(&data[4..], &mut gdi_dc_active) {
                    return None;
                }
            }
        } else if gdi_dc_active && is_nontrivial_gdi_draw(rtype) {
            // Fail closed: GetDC interleaved real GDI drawing!
            return None;
        }

        pos = end;
    }

    if !player.saw_header || !player.saw_eof {
        return None;
    }

    Some(player.sink.finish())
}

fn is_nontrivial_gdi_draw(rtype: u32) -> bool {
    matches!(
        rtype,
        EMR_POLYBEZIER
            | EMR_POLYGON
            | EMR_POLYLINE
            | EMR_POLYBEZIERTO
            | EMR_POLYLINETO
            | EMR_POLYPOLYLINE
            | EMR_POLYPOLYGON
            | EMR_SETPIXELV
            | EMR_ANGLEARC
            | EMR_ELLIPSE
            | EMR_RECTANGLE
            | EMR_ROUNDRECT
            | EMR_ARC
            | EMR_CHORD
            | EMR_PIE
            | EMR_LINETO
            | EMR_ARCTO
            | EMR_POLYDRAW
            | EMR_FILLPATH
            | EMR_STROKEANDFILLPATH
            | EMR_STROKEPATH
            | EMR_FILLRGN
            | EMR_FRAMERGN
            | EMR_PAINTRGN
            | EMR_BITBLT
            | EMR_STRETCHBLT
            | EMR_MASKBLT
            | EMR_PLGBLT
            | EMR_SETDIBITSTODEVICE
            | EMR_STRETCHDIBITS
            | EMR_EXTTEXTOUTA
            | EMR_EXTTEXTOUTW
            | EMR_POLYBEZIER16
            | EMR_POLYGON16
            | EMR_POLYLINE16
            | EMR_POLYBEZIERTO16
            | EMR_POLYLINETO16
            | EMR_POLYPOLYLINE16
            | EMR_POLYPOLYGON16
            | EMR_POLYDRAW16
            | EMR_POLYTEXTOUTA
            | EMR_POLYTEXTOUTW
            | EMR_SMALLTEXTOUT
            | EMR_ALPHABLEND
            | EMR_TRANSPARENTBLT
            | EMR_GRADIENTFILL
    )
}

// ============================================================================
// EMF+ Object Types
// ============================================================================

#[derive(Debug, Clone)]
enum EmfPlusBrush {
    Solid {
        color: ColorRef,
        alpha: f64,
    },
    Hatch {
        style: HatchStyle,
        fg: ColorRef,
        bg: Option<ColorRef>,
    },
    LinearGradient {
        rect: (f64, f64, f64, f64),
        stops: Vec<(f64, ColorRef, f64)>,
        transform: Option<Matrix2D>,
    },
    Texture {
        mime: String,
        data_base64: String,
        width: f64,
        height: f64,
    },
    PathGradient {
        color: ColorRef,
        alpha: f64,
    },
}

#[derive(Debug, Clone)]
struct EmfPlusPen {
    width: f64,
    brush: EmfPlusBrush,
    dash_array: Vec<f64>,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
}

#[derive(Debug, Clone)]
struct EmfPlusPath {
    cmds: Vec<PathCmd>,
}

#[derive(Debug, Clone)]
enum EmfPlusRegionNode {
    Rect(f64, f64, f64, f64),
    Path(Vec<PathCmd>),
    Empty,
    Infinite,
    Combine {
        op: u32,
        left: Box<EmfPlusRegionNode>,
        right: Box<EmfPlusRegionNode>,
    },
}

#[derive(Debug, Clone)]
enum EmfPlusImage {
    Encoded {
        mime: String,
        data_base64: String,
        width: f64,
        height: f64,
    },
    Metafile {
        bytes: Vec<u8>,
        is_wmf: bool,
    },
}

#[derive(Debug, Clone)]
struct EmfPlusFont {
    em_size: f64,
    size_unit: u32,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
    family: String,
}

#[derive(Debug, Clone, Default)]
struct EmfPlusStringFormat {
    alignment: u32,      // 0=Near, 1=Center, 2=Far
    line_alignment: u32, // 0=Near, 1=Center, 2=Far
}

#[derive(Debug, Clone)]
enum EmfPlusObject {
    Brush(EmfPlusBrush),
    Pen(EmfPlusPen),
    Path(EmfPlusPath),
    Region(EmfPlusRegionNode),
    Image(EmfPlusImage),
    Font(EmfPlusFont),
    StringFormat(EmfPlusStringFormat),
    ImageAttributes,
}

#[derive(Debug, Clone)]
struct EmfPlusState {
    world: Matrix2D,
    page_unit: u32,
    page_scale: f64,
    clip: GdiClipState,
}

struct EmfPlusPlayer {
    sink: PaintSink,
    base_matrix: Matrix2D,
    dpi_x: f64,
    dpi_y: f64,
    state: EmfPlusState,
    save_stack: Vec<(u32, EmfPlusState)>,
    objects: Vec<Option<EmfPlusObject>>,
    continuations: Vec<Option<(u8, usize, Vec<u8>)>>,
    saw_header: bool,
    saw_eof: bool,
    record_count: usize,
    total_points: usize,
    recursion_depth: u8,
}

impl EmfPlusPlayer {
    fn new(
        dest_x: f64,
        dest_y: f64,
        dest_w: f64,
        dest_h: f64,
        base_matrix: Matrix2D,
        recursion_depth: u8,
    ) -> Self {
        Self {
            sink: PaintSink::new(dest_x, dest_y, dest_w, dest_h),
            base_matrix,
            dpi_x: 96.0,
            dpi_y: 96.0,
            state: EmfPlusState {
                world: Matrix2D::IDENTITY,
                page_unit: 2, // UnitPixel
                page_scale: 1.0,
                clip: GdiClipState::default(),
            },
            save_stack: Vec::new(),
            objects: vec![None; EMFPLUS_OBJECT_SLOTS],
            continuations: vec![None; EMFPLUS_OBJECT_SLOTS],
            saw_header: false,
            saw_eof: false,
            record_count: 0,
            total_points: 0,
            recursion_depth,
        }
    }

    fn unit_to_px(&self, unit: u32) -> f64 {
        match unit {
            0..=2 => 1.0,            // World / Display / Pixel
            3 => self.dpi_x / 72.0,  // Point
            4 => self.dpi_x,         // Inch
            5 => self.dpi_x / 300.0, // Document (1/300 in)
            6 => self.dpi_x / 25.4,  // Millimeter
            _ => 1.0,
        }
    }

    fn total_matrix(&self) -> Matrix2D {
        let u = self.unit_to_px(self.state.page_unit) * self.state.page_scale;
        let page = Matrix2D::scale(u, u);
        self.state.world.multiply(page).multiply(self.base_matrix)
    }

    fn process_comment_chunk(&mut self, chunk: &[u8], gdi_dc_active: &mut bool) -> bool {
        let mut pos = 0usize;
        while pos + 12 <= chunk.len() {
            if self.record_count >= MAX_EMFPLUS_RECORDS {
                return false;
            }
            self.record_count += 1;

            let rtype = read_u16_le(chunk, pos).unwrap_or(0);
            let flags = read_u16_le(chunk, pos + 2).unwrap_or(0);
            let size = read_u32_le(chunk, pos + 4).unwrap_or(0) as usize;
            let data_size = read_u32_le(chunk, pos + 8).unwrap_or(0) as usize;

            if size < 12 || !size.is_multiple_of(4) || data_size > size - 12 {
                return false;
            }
            let Some(end) = pos.checked_add(size) else {
                return false;
            };
            if end > chunk.len() {
                return false;
            }
            let data = &chunk[pos + 12..pos + 12 + data_size];

            if !self.dispatch(rtype, flags, data, gdi_dc_active) {
                return false;
            }
            pos = end;
        }
        true
    }

    fn dispatch(&mut self, rtype: u16, flags: u16, data: &[u8], gdi_dc_active: &mut bool) -> bool {
        match rtype {
            EMFPLUS_HEADER => {
                self.saw_header = true;
                if data.len() >= 16 {
                    let dx = f64::from(read_u32_le(data, 8).unwrap_or(96));
                    let dy = f64::from(read_u32_le(data, 12).unwrap_or(96));
                    if dx > 1.0 && dx < 10_000.0 {
                        self.dpi_x = dx;
                    }
                    if dy > 1.0 && dy < 10_000.0 {
                        self.dpi_y = dy;
                    }
                }
                true
            }
            EMFPLUS_EOF => {
                self.saw_eof = true;
                true
            }
            EMFPLUS_GETDC => {
                *gdi_dc_active = true;
                true
            }
            EMFPLUS_COMMENT
            | EMFPLUS_SETRENDERINGORIGIN
            | EMFPLUS_SETANTIALIASMODE
            | EMFPLUS_SETTEXTRENDERINGHINT
            | EMFPLUS_SETTEXTCONTRAST
            | EMFPLUS_SETINTERPOLATIONMODE
            | EMFPLUS_SETPIXELOFFSETMODE
            | EMFPLUS_SETCOMPOSITINGMODE
            | EMFPLUS_SETCOMPOSITINGQUALITY => true,

            // ================================================================
            // Object Table (64 slots + continuation reassembly)
            // ================================================================
            EMFPLUS_OBJECT => self.handle_object(flags, data),

            // ================================================================
            // State Save / Restore / Containers
            // ================================================================
            EMFPLUS_SAVE | EMFPLUS_BEGINCONTAINERNOPARAMS => {
                if let Some(id) = read_u32_le(data, 0)
                    && self.save_stack.len() < MAX_SAVE_STACK
                {
                    self.save_stack.push((id, self.state.clone()));
                }
                true
            }
            EMFPLUS_BEGINCONTAINER => {
                // DestRect(16) + SrcRect(16) + StackIndex(4) => 36 bytes (or compressed 16+4)
                let compressed = (flags & 0x4000) != 0;
                let id_off = if compressed { 16 } else { 32 };
                if let Some(id) = read_u32_le(data, id_off)
                    && self.save_stack.len() < MAX_SAVE_STACK
                {
                    self.save_stack.push((id, self.state.clone()));
                }
                true
            }
            EMFPLUS_RESTORE | EMFPLUS_ENDCONTAINER => {
                if let Some(id) = read_u32_le(data, 0)
                    && let Some(pos) = self.save_stack.iter().rposition(|(sid, _)| *sid == id)
                {
                    let (_, saved) = self.save_stack[pos].clone();
                    self.save_stack.truncate(pos);
                    self.state = saved;
                    self.sink.sync_clip(&self.state.clip);
                }
                true
            }

            // ================================================================
            // World & Page Transforms
            // ================================================================
            EMFPLUS_SETWORLDTRANSFORM => {
                let Some(m) = read_matrix(data, 0) else {
                    return false;
                };
                self.state.world = m;
                true
            }
            EMFPLUS_RESETWORLDTRANSFORM => {
                self.state.world = Matrix2D::IDENTITY;
                true
            }
            EMFPLUS_MULTIPLYWORLDTRANSFORM => {
                let Some(m) = read_matrix(data, 0) else {
                    return false;
                };
                let post = (flags & 0x2000) != 0;
                self.state.world = if post {
                    self.state.world.right_multiply(m)
                } else {
                    self.state.world.left_multiply(m)
                };
                true
            }
            EMFPLUS_TRANSLATEWORLDTRANSFORM => {
                let (Some(dx), Some(dy)) = (read_f32_le(data, 0), read_f32_le(data, 4)) else {
                    return false;
                };
                if !dx.is_finite() || !dy.is_finite() {
                    return false;
                }
                let t = Matrix2D::translate(f64::from(dx), f64::from(dy));
                let post = (flags & 0x2000) != 0;
                self.state.world = if post {
                    self.state.world.right_multiply(t)
                } else {
                    self.state.world.left_multiply(t)
                };
                true
            }
            EMFPLUS_SCALEWORLDTRANSFORM => {
                let (Some(sx), Some(sy)) = (read_f32_le(data, 0), read_f32_le(data, 4)) else {
                    return false;
                };
                if !sx.is_finite() || !sy.is_finite() {
                    return false;
                }
                let s = Matrix2D::scale(f64::from(sx), f64::from(sy));
                let post = (flags & 0x2000) != 0;
                self.state.world = if post {
                    self.state.world.right_multiply(s)
                } else {
                    self.state.world.left_multiply(s)
                };
                true
            }
            EMFPLUS_ROTATEWORLDTRANSFORM => {
                let Some(angle) = read_f32_le(data, 0) else {
                    return false;
                };
                if !angle.is_finite() {
                    return false;
                }
                let r = Matrix2D::rotate_deg(f64::from(angle));
                let post = (flags & 0x2000) != 0;
                self.state.world = if post {
                    self.state.world.right_multiply(r)
                } else {
                    self.state.world.left_multiply(r)
                };
                true
            }
            EMFPLUS_SETPAGETRANSFORM => {
                let Some(scale) = read_f32_le(data, 0) else {
                    return false;
                };
                if !scale.is_finite() || scale <= 0.0 {
                    return false;
                }
                self.state.page_unit = u32::from(flags & 0xFF);
                self.state.page_scale = f64::from(scale);
                true
            }

            // ================================================================
            // Clipping
            // ================================================================
            EMFPLUS_RESETCLIP => {
                self.state.clip.reset();
                self.sink.sync_clip(&self.state.clip);
                true
            }
            EMFPLUS_SETCLIPRECT => {
                let Some((x, y, w, h)) = read_rect_f32(data, 0) else {
                    return false;
                };
                let (x0, y0, x1, y1) =
                    self.total_matrix()
                        .transform_rect_bounds(x, y, x + w, y + h);
                let combine = (flags >> 8) & 0x0F;
                self.apply_clip_rect(x0, y0, x1 - x0, y1 - y0, combine);
                true
            }
            EMFPLUS_SETCLIPPATH => {
                let slot = (flags & 0x3F) as usize;
                let combine = (flags >> 8) & 0x0F;
                if let Some(Some(EmfPlusObject::Path(p))) = self.objects.get(slot).cloned() {
                    let cmds = transform_cmds(&p.cmds, self.total_matrix());
                    let mode = combine_mode_from_emfplus(combine);
                    self.state
                        .clip
                        .combine_path(cmds, PolyFillMode::Alternate, mode);
                    self.sink.sync_clip(&self.state.clip);
                }
                true
            }
            EMFPLUS_SETCLIPREGION => {
                let slot = (flags & 0x3F) as usize;
                let combine = (flags >> 8) & 0x0F;
                if let Some(Some(EmfPlusObject::Region(node))) = self.objects.get(slot).cloned() {
                    let m = self.total_matrix();
                    if let Some((x, y, w, h)) = eval_region_bounds(&node, m, 0) {
                        self.apply_clip_rect(x, y, w, h, combine);
                    } else if matches!(node, EmfPlusRegionNode::Infinite) {
                        self.state.clip.reset();
                        self.sink.sync_clip(&self.state.clip);
                    }
                }
                true
            }
            EMFPLUS_OFFSETCLIP => {
                let (Some(dx), Some(dy)) = (read_f32_le(data, 0), read_f32_le(data, 4)) else {
                    return false;
                };
                if !dx.is_finite() || !dy.is_finite() {
                    return false;
                }
                let (vx, vy) = self
                    .total_matrix()
                    .transform_vec(f64::from(dx), f64::from(dy));
                self.state.clip.offset(vx, vy);
                self.sink.sync_clip(&self.state.clip);
                true
            }

            // ================================================================
            // Drawing Records
            // ================================================================
            EMFPLUS_CLEAR => {
                if let Some(argb) = read_u32_le(data, 0) {
                    let (c, a) = argb_to_color(argb);
                    self.sink.emit_solid_rect(
                        self.sink.dest_x,
                        self.sink.dest_y,
                        self.sink.dest_w,
                        self.sink.dest_h,
                        c,
                        a,
                        &self.state.clip,
                    );
                }
                true
            }
            EMFPLUS_FILLRECTS => self.handle_fill_rects(flags, data),
            EMFPLUS_DRAWRECTS => self.handle_draw_rects(flags, data),
            EMFPLUS_FILLPOLYGON => self.handle_fill_polygon(flags, data),
            EMFPLUS_DRAWLINES => self.handle_draw_lines(flags, data),
            EMFPLUS_FILLELLIPSE => self.handle_fill_ellipse(flags, data),
            EMFPLUS_DRAWELLIPSE => self.handle_draw_ellipse(flags, data),
            EMFPLUS_FILLPIE => self.handle_pie_or_arc(flags, data, true, true),
            EMFPLUS_DRAWPIE => self.handle_pie_or_arc(flags, data, false, true),
            EMFPLUS_DRAWARC => self.handle_pie_or_arc(flags, data, false, false),
            EMFPLUS_FILLREGION => self.handle_fill_region(flags, data),
            EMFPLUS_FILLPATH => self.handle_fill_path(flags, data),
            EMFPLUS_DRAWPATH => self.handle_draw_path(flags, data),
            EMFPLUS_FILLCLOSEDCURVE => self.handle_curve(flags, data, true, true),
            EMFPLUS_DRAWCLOSEDCURVE => self.handle_curve(flags, data, false, true),
            EMFPLUS_DRAWCURVE => self.handle_curve(flags, data, false, false),
            EMFPLUS_DRAWBEZIERS => self.handle_draw_beziers(flags, data),
            EMFPLUS_DRAWIMAGE => self.handle_draw_image(flags, data),
            EMFPLUS_DRAWIMAGEPOINTS => self.handle_draw_image_points(flags, data),
            EMFPLUS_DRAWSTRING => self.handle_draw_string(flags, data),
            EMFPLUS_DRAWDRIVERSTRING => self.handle_draw_driver_string(flags, data),

            // Fail closed on any unknown/unsupported EMF+ drawing/effect record!
            _ => false,
        }
    }

    fn apply_clip_rect(&mut self, x: f64, y: f64, w: f64, h: f64, combine: u16) {
        match combine {
            0 => self.state.clip.set_rect(x, y, w, h),       // Replace
            1 => self.state.clip.intersect_rect(x, y, w, h), // Intersect
            4 => self.state.clip.exclude_rect(x, y, w, h),   // Exclude
            2 => {
                // Union
                let cmds = rect_to_path(x, y, w, h);
                self.state
                    .clip
                    .combine_path(cmds, PolyFillMode::Winding, RegionCombineMode::Or);
            }
            _ => self.state.clip.intersect_rect(x, y, w, h),
        }
        self.sink.sync_clip(&self.state.clip);
    }

    fn resolve_brush_arg(&self, flags: u16, brush_id_or_color: u32) -> Option<EmfPlusBrush> {
        if (flags & 0x8000) != 0 {
            let (color, alpha) = argb_to_color(brush_id_or_color);
            Some(EmfPlusBrush::Solid { color, alpha })
        } else {
            let slot = (brush_id_or_color & 0x3F) as usize;
            match self.objects.get(slot).and_then(|o| o.as_ref()) {
                Some(EmfPlusObject::Brush(b)) => Some(b.clone()),
                _ => None,
            }
        }
    }

    fn resolve_pen(&self, slot: usize) -> Option<EmfPlusPen> {
        match self.objects.get(slot & 0x3F).and_then(|o| o.as_ref()) {
            Some(EmfPlusObject::Pen(p)) => Some(p.clone()),
            _ => None,
        }
    }

    fn brush_to_scene_fill(&self, brush: &EmfPlusBrush) -> SceneFill {
        match brush {
            EmfPlusBrush::Solid { color, alpha } | EmfPlusBrush::PathGradient { color, alpha } => {
                SceneFill::Solid {
                    color: *color,
                    alpha: *alpha,
                }
            }
            EmfPlusBrush::Hatch { style, fg, bg } => SceneFill::Hatch {
                style: *style,
                fg: *fg,
                bg: *bg,
            },
            EmfPlusBrush::LinearGradient {
                rect: (x, y, w, _h),
                stops,
                transform,
            } => {
                let m = match transform {
                    Some(tm) => tm.multiply(self.total_matrix()),
                    None => self.total_matrix(),
                };
                let (x1, y1) = m.transform_point(*x, *y);
                let (x2, y2) = m.transform_point(*x + *w, *y);
                SceneFill::LinearGradient {
                    x1,
                    y1,
                    x2,
                    y2,
                    stops: stops.clone(),
                }
            }
            EmfPlusBrush::Texture {
                mime,
                data_base64,
                width,
                height,
            } => SceneFill::Pattern {
                mime: mime.clone(),
                data_base64: data_base64.clone(),
                tile_w: *width,
                tile_h: *height,
            },
        }
    }

    fn pen_to_scene_stroke(&self, pen: &EmfPlusPen) -> SceneStroke {
        let (color, alpha) = match &pen.brush {
            EmfPlusBrush::Solid { color, alpha } | EmfPlusBrush::PathGradient { color, alpha } => {
                (*color, *alpha)
            }
            EmfPlusBrush::Hatch { fg, .. } => (*fg, 1.0),
            EmfPlusBrush::LinearGradient { stops, .. } => stops
                .first()
                .map(|(_, c, a)| (*c, *a))
                .unwrap_or((ColorRef::BLACK, 1.0)),
            EmfPlusBrush::Texture { .. } => (ColorRef::BLACK, 1.0),
        };
        let scale = self.total_matrix().scale_factor().max(1e-6);
        SceneStroke {
            color,
            alpha,
            width: (pen.width.max(1.0) * scale).max(0.75),
            dash_array: pen.dash_array.clone(),
            cap: pen.cap,
            join: pen.join,
            miter_limit: pen.miter_limit,
        }
    }

    // ========================================================================
    // Object Parsing
    // ========================================================================

    fn handle_object(&mut self, flags: u16, data: &[u8]) -> bool {
        let slot = (flags & 0x3F) as usize;
        let obj_type = ((flags >> 8) & 0x7F) as u8;
        let is_continued = (flags & 0x8000) != 0;

        if is_continued {
            if self.continuations[slot].is_none() {
                if data.len() < 4 {
                    return false;
                }
                let total_size = read_u32_le(data, 0).unwrap_or(0) as usize;
                if total_size > MAX_CONTINUATION_BYTES {
                    return false;
                }
                let mut buf = Vec::with_capacity(total_size.min(65_536));
                buf.extend_from_slice(&data[4..]);
                self.continuations[slot] = Some((obj_type, total_size, buf));
            } else if let Some((_, _, ref mut buf)) = self.continuations[slot] {
                if buf.len().saturating_add(data.len()) > MAX_CONTINUATION_BYTES {
                    return false;
                }
                buf.extend_from_slice(data);
            }
            return true;
        }

        let owned_buf;
        let payload: &[u8] = if let Some((cont_type, _, mut buf)) = self.continuations[slot].take()
        {
            if cont_type == obj_type {
                if buf.len().saturating_add(data.len()) > MAX_CONTINUATION_BYTES {
                    return false;
                }
                buf.extend_from_slice(data);
                owned_buf = buf;
                &owned_buf
            } else {
                data
            }
        } else {
            data
        };

        let parsed = match obj_type {
            OBJ_BRUSH => parse_emfplus_brush(payload).map(EmfPlusObject::Brush),
            OBJ_PEN => parse_emfplus_pen(payload).map(EmfPlusObject::Pen),
            OBJ_PATH => {
                parse_emfplus_path(payload, &mut self.total_points).map(EmfPlusObject::Path)
            }
            OBJ_REGION => parse_emfplus_region(payload).map(EmfPlusObject::Region),
            OBJ_IMAGE => parse_emfplus_image(payload).map(EmfPlusObject::Image),
            OBJ_FONT => parse_emfplus_font(payload).map(EmfPlusObject::Font),
            OBJ_STRINGFORMAT => {
                parse_emfplus_string_format(payload).map(EmfPlusObject::StringFormat)
            }
            OBJ_IMAGEATTRIBUTES => Some(EmfPlusObject::ImageAttributes),
            _ => None,
        };
        if let Some(obj) = parsed {
            self.objects[slot] = Some(obj);
        }
        true
    }

    // ========================================================================
    // Drawing Record Handlers
    // ========================================================================

    fn handle_fill_rects(&mut self, flags: u16, data: &[u8]) -> bool {
        if data.len() < 8 {
            return false;
        }
        let brush_arg = read_u32_le(data, 0).unwrap_or(0);
        let count = (read_u32_le(data, 4).unwrap_or(0) as usize).min(16_384);
        let Some(brush) = self.resolve_brush_arg(flags, brush_arg) else {
            return true;
        };
        let fill = self.brush_to_scene_fill(&brush);
        let compressed = (flags & 0x4000) != 0;
        let stride = if compressed { 8 } else { 16 };
        let m = self.total_matrix();
        for i in 0..count {
            let off = 8 + i * stride;
            let Some((x, y, w, h)) = read_rect_opt(data, off, compressed) else {
                break;
            };
            let cmds = transform_cmds(&rect_to_path(x, y, w, h), m);
            self.sink.emit_styled_path(
                cmds,
                Some(fill.clone()),
                PolyFillMode::Alternate,
                None,
                &self.state.clip,
            );
        }
        true
    }

    fn handle_draw_rects(&mut self, flags: u16, data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }
        let count = (read_u32_le(data, 0).unwrap_or(0) as usize).min(16_384);
        let Some(pen) = self.resolve_pen((flags & 0x3F) as usize) else {
            return true;
        };
        let stroke = self.pen_to_scene_stroke(&pen);
        let compressed = (flags & 0x4000) != 0;
        let stride = if compressed { 8 } else { 16 };
        let m = self.total_matrix();
        for i in 0..count {
            let off = 4 + i * stride;
            let Some((x, y, w, h)) = read_rect_opt(data, off, compressed) else {
                break;
            };
            let cmds = transform_cmds(&rect_to_path(x, y, w, h), m);
            self.sink.emit_styled_path(
                cmds,
                None,
                PolyFillMode::Alternate,
                Some(stroke.clone()),
                &self.state.clip,
            );
        }
        true
    }

    fn handle_fill_polygon(&mut self, flags: u16, data: &[u8]) -> bool {
        if data.len() < 8 {
            return false;
        }
        let brush_arg = read_u32_le(data, 0).unwrap_or(0);
        let count = read_u32_le(data, 4).unwrap_or(0) as usize;
        let Some(brush) = self.resolve_brush_arg(flags, brush_arg) else {
            return true;
        };
        let pts = read_emfplus_points(data, 8, count, flags, &mut self.total_points);
        if pts.len() < 2 {
            return true;
        }
        let m = self.total_matrix();
        let mut cmds = Vec::with_capacity(pts.len() + 1);
        for (i, &(px, py)) in pts.iter().enumerate() {
            let (tx, ty) = m.transform_point(px, py);
            if i == 0 {
                cmds.push(PathCmd::MoveTo { x: tx, y: ty });
            } else {
                cmds.push(PathCmd::LineTo { x: tx, y: ty });
            }
        }
        cmds.push(PathCmd::Close);
        let fill = self.brush_to_scene_fill(&brush);
        self.sink.emit_styled_path(
            cmds,
            Some(fill),
            PolyFillMode::Alternate,
            None,
            &self.state.clip,
        );
        true
    }

    fn handle_draw_lines(&mut self, flags: u16, data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }
        let count = read_u32_le(data, 0).unwrap_or(0) as usize;
        let Some(pen) = self.resolve_pen((flags & 0x3F) as usize) else {
            return true;
        };
        let closed = (flags & 0x2000) != 0;
        let pts = read_emfplus_points(data, 4, count, flags, &mut self.total_points);
        if pts.len() < 2 {
            return true;
        }
        let m = self.total_matrix();
        let mut cmds = Vec::with_capacity(pts.len() + 1);
        for (i, &(px, py)) in pts.iter().enumerate() {
            let (tx, ty) = m.transform_point(px, py);
            if i == 0 {
                cmds.push(PathCmd::MoveTo { x: tx, y: ty });
            } else {
                cmds.push(PathCmd::LineTo { x: tx, y: ty });
            }
        }
        if closed {
            cmds.push(PathCmd::Close);
        }
        let stroke = self.pen_to_scene_stroke(&pen);
        self.sink.emit_styled_path(
            cmds,
            None,
            PolyFillMode::Alternate,
            Some(stroke),
            &self.state.clip,
        );
        true
    }

    fn handle_fill_ellipse(&mut self, flags: u16, data: &[u8]) -> bool {
        let compressed = (flags & 0x4000) != 0;
        let Some(brush_arg) = read_u32_le(data, 0) else {
            return false;
        };
        let Some((x, y, w, h)) = read_rect_opt(data, 4, compressed) else {
            return false;
        };
        if let Some(brush) = self.resolve_brush_arg(flags, brush_arg) {
            let cmds = transform_cmds(
                &ellipse_to_beziers(x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5),
                self.total_matrix(),
            );
            let fill = self.brush_to_scene_fill(&brush);
            self.sink.emit_styled_path(
                cmds,
                Some(fill),
                PolyFillMode::Alternate,
                None,
                &self.state.clip,
            );
        }
        true
    }

    fn handle_draw_ellipse(&mut self, flags: u16, data: &[u8]) -> bool {
        let compressed = (flags & 0x4000) != 0;
        let Some((x, y, w, h)) = read_rect_opt(data, 0, compressed) else {
            return false;
        };
        if let Some(pen) = self.resolve_pen((flags & 0x3F) as usize) {
            let cmds = transform_cmds(
                &ellipse_to_beziers(x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5),
                self.total_matrix(),
            );
            let stroke = self.pen_to_scene_stroke(&pen);
            self.sink.emit_styled_path(
                cmds,
                None,
                PolyFillMode::Alternate,
                Some(stroke),
                &self.state.clip,
            );
        }
        true
    }

    fn handle_pie_or_arc(&mut self, flags: u16, data: &[u8], is_fill: bool, is_pie: bool) -> bool {
        let compressed = (flags & 0x4000) != 0;
        let off = if is_fill { 4 } else { 0 };
        let (Some(start_deg), Some(sweep_deg)) =
            (read_f32_le(data, off), read_f32_le(data, off + 4))
        else {
            return false;
        };
        if !start_deg.is_finite() || !sweep_deg.is_finite() {
            return false;
        }
        let Some((x, y, w, h)) = read_rect_opt(data, off + 8, compressed) else {
            return false;
        };
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let rx = w * 0.5;
        let ry = h * 0.5;

        let mut local = Vec::new();
        if is_pie {
            local.push(PathCmd::MoveTo { x: cx, y: cy });
            local.extend(arc_to_beziers(
                cx,
                cy,
                rx,
                ry,
                f64::from(start_deg).to_radians(),
                f64::from(sweep_deg).to_radians(),
                false,
            ));
            local.push(PathCmd::Close);
        } else {
            local.extend(arc_to_beziers(
                cx,
                cy,
                rx,
                ry,
                f64::from(start_deg).to_radians(),
                f64::from(sweep_deg).to_radians(),
                true,
            ));
        }
        let cmds = transform_cmds(&local, self.total_matrix());
        if is_fill {
            let brush_arg = read_u32_le(data, 0).unwrap_or(0);
            if let Some(brush) = self.resolve_brush_arg(flags, brush_arg) {
                let fill = self.brush_to_scene_fill(&brush);
                self.sink.emit_styled_path(
                    cmds,
                    Some(fill),
                    PolyFillMode::Alternate,
                    None,
                    &self.state.clip,
                );
            }
        } else if let Some(pen) = self.resolve_pen((flags & 0x3F) as usize) {
            let stroke = self.pen_to_scene_stroke(&pen);
            self.sink.emit_styled_path(
                cmds,
                None,
                PolyFillMode::Alternate,
                Some(stroke),
                &self.state.clip,
            );
        }
        true
    }

    fn handle_fill_region(&mut self, flags: u16, data: &[u8]) -> bool {
        let Some(brush_arg) = read_u32_le(data, 0) else {
            return false;
        };
        let rgn_slot = (flags & 0x3F) as usize;
        if let (Some(brush), Some(Some(EmfPlusObject::Region(node)))) = (
            self.resolve_brush_arg(flags, brush_arg),
            self.objects.get(rgn_slot).cloned(),
        ) {
            let m = self.total_matrix();
            if let Some((x, y, w, h)) = eval_region_bounds(&node, m, 0) {
                let fill = self.brush_to_scene_fill(&brush);
                self.sink.emit_styled_path(
                    rect_to_path(x, y, w, h),
                    Some(fill),
                    PolyFillMode::Alternate,
                    None,
                    &self.state.clip,
                );
            }
        }
        true
    }

    fn handle_fill_path(&mut self, flags: u16, data: &[u8]) -> bool {
        let Some(brush_arg) = read_u32_le(data, 0) else {
            return false;
        };
        let path_slot = (flags & 0x3F) as usize;
        if let (Some(brush), Some(Some(EmfPlusObject::Path(p)))) = (
            self.resolve_brush_arg(flags, brush_arg),
            self.objects.get(path_slot).cloned(),
        ) {
            let cmds = transform_cmds(&p.cmds, self.total_matrix());
            let fill = self.brush_to_scene_fill(&brush);
            self.sink.emit_styled_path(
                cmds,
                Some(fill),
                PolyFillMode::Alternate,
                None,
                &self.state.clip,
            );
        }
        true
    }

    fn handle_draw_path(&mut self, flags: u16, data: &[u8]) -> bool {
        let Some(pen_id) = read_u32_le(data, 0) else {
            return false;
        };
        let path_slot = (flags & 0x3F) as usize;
        if let (Some(pen), Some(Some(EmfPlusObject::Path(p)))) = (
            self.resolve_pen(pen_id as usize),
            self.objects.get(path_slot).cloned(),
        ) {
            let cmds = transform_cmds(&p.cmds, self.total_matrix());
            let stroke = self.pen_to_scene_stroke(&pen);
            self.sink.emit_styled_path(
                cmds,
                None,
                PolyFillMode::Alternate,
                Some(stroke),
                &self.state.clip,
            );
        }
        true
    }

    fn handle_curve(&mut self, flags: u16, data: &[u8], is_fill: bool, closed: bool) -> bool {
        let (tension, count, pts_off) = if is_fill {
            // BrushId(4), Tension(4), Count(4), Points...
            if data.len() < 12 {
                return false;
            }
            let t = f64::from(read_f32_le(data, 4).unwrap_or(0.5));
            let c = read_u32_le(data, 8).unwrap_or(0) as usize;
            (t, c, 12usize)
        } else if closed {
            // Tension(4), Count(4), Points...
            if data.len() < 8 {
                return false;
            }
            let t = f64::from(read_f32_le(data, 0).unwrap_or(0.5));
            let c = read_u32_le(data, 4).unwrap_or(0) as usize;
            (t, c, 8usize)
        } else {
            // DrawCurve: Tension(4), Offset(4), NumSegments(4), Count(4), Points...
            if data.len() < 16 {
                return false;
            }
            let t = f64::from(read_f32_le(data, 0).unwrap_or(0.5));
            let c = read_u32_le(data, 12).unwrap_or(0) as usize;
            (t, c, 16usize)
        };
        if !tension.is_finite() {
            return false;
        }
        let pts = read_emfplus_points(data, pts_off, count, flags, &mut self.total_points);
        let local = cardinal_spline_to_beziers(&pts, tension, closed);
        let cmds = transform_cmds(&local, self.total_matrix());
        if is_fill {
            let brush_arg = read_u32_le(data, 0).unwrap_or(0);
            if let Some(brush) = self.resolve_brush_arg(flags, brush_arg) {
                let fill = self.brush_to_scene_fill(&brush);
                let rule = if (flags & 0x2000) != 0 {
                    PolyFillMode::Winding
                } else {
                    PolyFillMode::Alternate
                };
                self.sink
                    .emit_styled_path(cmds, Some(fill), rule, None, &self.state.clip);
            }
        } else if let Some(pen) = self.resolve_pen((flags & 0x3F) as usize) {
            let stroke = self.pen_to_scene_stroke(&pen);
            self.sink.emit_styled_path(
                cmds,
                None,
                PolyFillMode::Alternate,
                Some(stroke),
                &self.state.clip,
            );
        }
        true
    }

    fn handle_draw_beziers(&mut self, flags: u16, data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }
        let count = read_u32_le(data, 0).unwrap_or(0) as usize;
        let Some(pen) = self.resolve_pen((flags & 0x3F) as usize) else {
            return true;
        };
        let pts = read_emfplus_points(data, 4, count, flags, &mut self.total_points);
        if pts.len() < 4 {
            return true;
        }
        let m = self.total_matrix();
        let p0 = m.transform_point(pts[0].0, pts[0].1);
        let mut cmds = vec![PathCmd::MoveTo { x: p0.0, y: p0.1 }];
        let mut i = 1;
        while i + 2 < pts.len() {
            let c1 = m.transform_point(pts[i].0, pts[i].1);
            let c2 = m.transform_point(pts[i + 1].0, pts[i + 1].1);
            let ep = m.transform_point(pts[i + 2].0, pts[i + 2].1);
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
        let stroke = self.pen_to_scene_stroke(&pen);
        self.sink.emit_styled_path(
            cmds,
            None,
            PolyFillMode::Alternate,
            Some(stroke),
            &self.state.clip,
        );
        true
    }

    fn handle_draw_image(&mut self, flags: u16, data: &[u8]) -> bool {
        // ImageAttributesID(4), SrcUnit(4), SrcRect(16), RectData(8 or 16)
        let compressed = (flags & 0x4000) != 0;
        let Some((dx, dy, dw, dh)) = read_rect_opt(data, 24, compressed) else {
            return false;
        };
        let (x0, y0, x1, y1) = self
            .total_matrix()
            .transform_rect_bounds(dx, dy, dx + dw, dy + dh);
        let img_slot = (flags & 0x3F) as usize;
        self.emit_image_slot(img_slot, x0, y0, x1 - x0, y1 - y0);
        true
    }

    fn handle_draw_image_points(&mut self, flags: u16, data: &[u8]) -> bool {
        // ImageAttributesID(4), SrcUnit(4), SrcRect(16), Count(4, must be 3), Points[3]
        if data.len() < 28 {
            return false;
        }
        let Some((sx, sy, sw, sh)) = read_rect_f32(data, 8) else {
            return false;
        };
        let count = read_u32_le(data, 24).unwrap_or(0) as usize;
        if count != 3 {
            return false;
        }
        let pts = read_emfplus_points(data, 28, 3, flags, &mut self.total_points);
        if pts.len() != 3 {
            return false;
        }
        let m = self.total_matrix();
        let p0 = m.transform_point(pts[0].0, pts[0].1);
        let p1 = m.transform_point(pts[1].0, pts[1].1);
        let p2 = m.transform_point(pts[2].0, pts[2].1);
        let _affine = Matrix2D::solve_parallelogram(sx, sy, sw, sh, p0, p1, p2);
        let p3 = (p1.0 + p2.0 - p0.0, p1.1 + p2.1 - p0.1);
        let min_x = p0.0.min(p1.0).min(p2.0).min(p3.0);
        let max_x = p0.0.max(p1.0).max(p2.0).max(p3.0);
        let min_y = p0.1.min(p1.1).min(p2.1).min(p3.1);
        let max_y = p0.1.max(p1.1).max(p2.1).max(p3.1);
        let img_slot = (flags & 0x3F) as usize;
        self.emit_image_slot(img_slot, min_x, min_y, max_x - min_x, max_y - min_y);
        true
    }

    fn emit_image_slot(&mut self, slot: usize, x: f64, y: f64, w: f64, h: f64) {
        let Some(Some(EmfPlusObject::Image(img))) = self.objects.get(slot).cloned() else {
            return;
        };
        match img {
            EmfPlusImage::Encoded {
                mime, data_base64, ..
            } => {
                self.sink
                    .emit_encoded_image(x, y, w, h, &mime, data_base64, &self.state.clip);
            }
            EmfPlusImage::Metafile { bytes, is_wmf } => {
                if self.recursion_depth >= MAX_RECURSION_DEPTH {
                    return;
                }
                let nested = if is_wmf {
                    wmf::parse_wmf_to_scene_with_depth(&bytes, x, y, w, h, self.recursion_depth + 1)
                        .ok()
                } else {
                    parse_emf_to_scene_with_depth(&bytes, x, y, w, h, self.recursion_depth + 1).ok()
                };
                if let Some(scene) = nested {
                    self.sink.merge_scene(scene);
                }
            }
        }
    }

    fn handle_draw_string(&mut self, flags: u16, data: &[u8]) -> bool {
        // BrushId(4), FormatId(4), Length(4), LayoutRect(16), StringData(Length*2 UTF-16LE)
        if data.len() < 28 {
            return false;
        }
        let brush_arg = read_u32_le(data, 0).unwrap_or(0);
        let format_id = read_u32_le(data, 4).unwrap_or(0) as usize;
        let len = (read_u32_le(data, 8).unwrap_or(0) as usize).min(32_768);
        let Some((rx, ry, rw, rh)) = read_rect_f32(data, 12) else {
            return false;
        };
        let str_bytes = data
            .get(28..28 + len.saturating_mul(2).min(data.len().saturating_sub(28)))
            .unwrap_or(&[]);
        let text = decode_utf16le(str_bytes, true);
        if text.is_empty() {
            return true;
        }

        let font_slot = (flags & 0x3F) as usize;
        let font = match self.objects.get(font_slot).and_then(|o| o.as_ref()) {
            Some(EmfPlusObject::Font(f)) => f.clone(),
            _ => EmfPlusFont {
                em_size: 12.0,
                size_unit: 2,
                bold: false,
                italic: false,
                underline: false,
                strikeout: false,
                family: "sans-serif".to_string(),
            },
        };
        let fmt = match self.objects.get(format_id & 0x3F).and_then(|o| o.as_ref()) {
            Some(EmfPlusObject::StringFormat(sf)) => sf.clone(),
            _ => EmfPlusStringFormat::default(),
        };
        let (color, alpha) = match self.resolve_brush_arg(flags, brush_arg) {
            Some(EmfPlusBrush::Solid { color, alpha }) => (color, alpha),
            _ => (ColorRef::BLACK, 1.0),
        };

        let m = self.total_matrix();
        let (tx, ty) = m.transform_point(rx, ry);
        let scale = m.scale_factor().max(1e-6);
        let font_px = (font.em_size * self.unit_to_px(font.size_unit) * scale).clamp(4.0, 512.0);
        let text_w = estimate_text_width_px(&text, font_px);
        let box_w = rw * scale;
        let box_h = rh * scale;

        let x = match fmt.alignment {
            1 if box_w > 0.0 => tx + (box_w - text_w) * 0.5,
            2 if box_w > 0.0 => tx + (box_w - text_w),
            _ => tx,
        };
        let y = match fmt.line_alignment {
            1 if box_h > 0.0 => ty + box_h * 0.5 + font_px * 0.35,
            2 if box_h > 0.0 => ty + box_h - font_px * 0.2,
            _ => ty + font_px * 0.85,
        };

        self.sink.emit_text_direct(
            x,
            y,
            &text,
            &font.family,
            font_px,
            font.bold,
            font.italic,
            font.underline,
            font.strikeout,
            color,
            alpha,
            text_w,
            m.rotation_deg(),
            &self.state.clip,
        );
        true
    }

    fn handle_draw_driver_string(&mut self, flags: u16, data: &[u8]) -> bool {
        // BrushId(4), DriverStringOptionsFlags(4), MatrixPresent(4), GlyphCount(4),
        // Glyphs[GlyphCount * 2], GlyphPos[GlyphCount * 8]
        if data.len() < 16 {
            return false;
        }
        let brush_arg = read_u32_le(data, 0).unwrap_or(0);
        let opt_flags = read_u32_le(data, 4).unwrap_or(0);
        let count = (read_u32_le(data, 12).unwrap_or(0) as usize).min(4096);
        if count == 0 {
            return true;
        }
        // Only render when CmapLookup flag (0x01) means UTF-16 codepoints
        if (opt_flags & 0x01) == 0 {
            return true;
        }
        let glyphs_end = 16usize.saturating_add(count * 2);
        let pos_start = (glyphs_end + 3) & !3;
        if pos_start + count * 8 > data.len() {
            return true;
        }

        let font_slot = (flags & 0x3F) as usize;
        let font = match self.objects.get(font_slot).and_then(|o| o.as_ref()) {
            Some(EmfPlusObject::Font(f)) => f.clone(),
            _ => EmfPlusFont {
                em_size: 12.0,
                size_unit: 2,
                bold: false,
                italic: false,
                underline: false,
                strikeout: false,
                family: "sans-serif".to_string(),
            },
        };
        let (color, alpha) = match self.resolve_brush_arg(flags, brush_arg) {
            Some(EmfPlusBrush::Solid { color, alpha }) => (color, alpha),
            _ => (ColorRef::BLACK, 1.0),
        };

        let m = self.total_matrix();
        let scale = m.scale_factor().max(1e-6);
        let font_px = (font.em_size * self.unit_to_px(font.size_unit) * scale).clamp(4.0, 512.0);
        let text = decode_utf16le(&data[16..glyphs_end], false);
        let (gx, gy) = (
            f64::from(read_f32_le(data, pos_start).unwrap_or(0.0)),
            f64::from(read_f32_le(data, pos_start + 4).unwrap_or(0.0)),
        );
        if !gx.is_finite() || !gy.is_finite() {
            return false;
        }
        let (tx, ty) = m.transform_point(gx, gy);
        let width_px = estimate_text_width_px(&text, font_px);
        self.sink.emit_text_direct(
            tx,
            ty,
            &text,
            &font.family,
            font_px,
            font.bold,
            font.italic,
            font.underline,
            font.strikeout,
            color,
            alpha,
            width_px,
            m.rotation_deg(),
            &self.state.clip,
        );
        true
    }
}

// ============================================================================
// EMF+ Binary Parsers
// ============================================================================

fn argb_to_color(argb: u32) -> (ColorRef, f64) {
    let a = ((argb >> 24) & 0xFF) as u8;
    let r = ((argb >> 16) & 0xFF) as u8;
    let g = ((argb >> 8) & 0xFF) as u8;
    let b = (argb & 0xFF) as u8;
    (ColorRef::rgb(r, g, b), f64::from(a) / 255.0)
}

fn read_matrix(b: &[u8], off: usize) -> Option<Matrix2D> {
    Matrix2D::from_xform(
        read_f32_le(b, off)?,
        read_f32_le(b, off + 4)?,
        read_f32_le(b, off + 8)?,
        read_f32_le(b, off + 12)?,
        read_f32_le(b, off + 16)?,
        read_f32_le(b, off + 20)?,
    )
}

fn read_rect_f32(b: &[u8], off: usize) -> Option<(f64, f64, f64, f64)> {
    let x = f64::from(read_f32_le(b, off)?);
    let y = f64::from(read_f32_le(b, off + 4)?);
    let w = f64::from(read_f32_le(b, off + 8)?);
    let h = f64::from(read_f32_le(b, off + 12)?);
    (x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()).then_some((x, y, w, h))
}

fn read_rect_opt(b: &[u8], off: usize, compressed: bool) -> Option<(f64, f64, f64, f64)> {
    if compressed {
        Some((
            f64::from(read_i16_le(b, off)?),
            f64::from(read_i16_le(b, off + 2)?),
            f64::from(read_i16_le(b, off + 4)?),
            f64::from(read_i16_le(b, off + 6)?),
        ))
    } else {
        read_rect_f32(b, off)
    }
}

fn read_emfplus_points(
    data: &[u8],
    start: usize,
    count: usize,
    flags: u16,
    budget: &mut usize,
) -> Vec<(f64, f64)> {
    let compressed = (flags & 0x4000) != 0;
    let relative = (flags & 0x0800) != 0;
    let remaining_budget = MAX_EMFPLUS_POINTS.saturating_sub(*budget);
    let n = count.min(remaining_budget);
    let mut pts = Vec::with_capacity(n.min(4096));

    if relative {
        let mut off = start;
        let mut cx = 0.0;
        let mut cy = 0.0;
        for _ in 0..n {
            let Some((dx, next1)) = read_point_r_coord(data, off) else {
                break;
            };
            let Some((dy, next2)) = read_point_r_coord(data, next1) else {
                break;
            };
            cx += dx;
            cy += dy;
            pts.push((cx, cy));
            off = next2;
        }
    } else if compressed {
        for i in 0..n {
            let o = start + i * 4;
            if let (Some(x), Some(y)) = (read_i16_le(data, o), read_i16_le(data, o + 2)) {
                pts.push((f64::from(x), f64::from(y)));
            } else {
                break;
            }
        }
    } else {
        for i in 0..n {
            let o = start + i * 8;
            if let (Some(x), Some(y)) = (read_f32_le(data, o), read_f32_le(data, o + 4))
                && x.is_finite()
                && y.is_finite()
            {
                pts.push((f64::from(x), f64::from(y)));
            } else {
                break;
            }
        }
    }
    *budget = budget.saturating_add(pts.len());
    pts
}

fn read_point_r_coord(data: &[u8], off: usize) -> Option<(f64, usize)> {
    let b0 = *data.get(off)?;
    if (b0 & 0x80) == 0 {
        // 7-bit signed
        let val = if (b0 & 0x40) != 0 {
            (b0 | 0x80) as i8
        } else {
            b0 as i8
        };
        Some((f64::from(val), off + 1))
    } else {
        let b1 = *data.get(off + 1)?;
        let raw = ((u16::from(b0 & 0x7F)) << 8) | u16::from(b1);
        let signed = if (raw & 0x4000) != 0 {
            (raw | 0x8000) as i16
        } else {
            raw as i16
        };
        Some((f64::from(signed), off + 2))
    }
}

fn parse_emfplus_brush(data: &[u8]) -> Option<EmfPlusBrush> {
    // Version(4), BrushType(4), BrushData[...]
    if data.len() < 12 {
        return None;
    }
    let btype = read_u32_le(data, 4)?;
    match btype {
        0 => {
            // SolidColor
            let (color, alpha) = argb_to_color(read_u32_le(data, 8)?);
            Some(EmfPlusBrush::Solid { color, alpha })
        }
        1 => {
            // HatchFill: HatchStyle(4), ForeColor(4), BackColor(4)
            if data.len() < 20 {
                return None;
            }
            let h = read_u32_le(data, 8)?;
            let (fg, _) = argb_to_color(read_u32_le(data, 12)?);
            let (bg_c, bg_a) = argb_to_color(read_u32_le(data, 16)?);
            let style = match h {
                0 => HatchStyle::Horizontal,
                1 => HatchStyle::Vertical,
                2 => HatchStyle::BackSlash,
                3 => HatchStyle::Slash,
                4 => HatchStyle::Cross,
                _ => HatchStyle::CrossDiagonal,
            };
            Some(EmfPlusBrush::Hatch {
                style,
                fg,
                bg: (bg_a > 0.01).then_some(bg_c),
            })
        }
        2 => {
            // TextureFill: BrushDataFlags(4), WrapMode(4), [Transform(24)], ImageObject...
            let bflags = read_u32_le(data, 8)?;
            let mut off = 16usize;
            if (bflags & 0x02) != 0 {
                off += 24;
            }
            if let Some(EmfPlusImage::Encoded {
                mime,
                data_base64,
                width,
                height,
            }) = data.get(off..).and_then(parse_emfplus_image)
            {
                Some(EmfPlusBrush::Texture {
                    mime,
                    data_base64,
                    width,
                    height,
                })
            } else {
                None
            }
        }
        3 => {
            // PathGradient: BrushDataFlags(4), WrapMode(4), CenterColor(4)
            let (color, alpha) = argb_to_color(read_u32_le(data, 16)?);
            Some(EmfPlusBrush::PathGradient { color, alpha })
        }
        4 => {
            // LinearGradient: BrushDataFlags(4), WrapMode(4), RectF(16), StartColor(4), EndColor(4),
            // Reserved1(4), Reserved2(4), [Transform(24)], [PresetColors]
            if data.len() < 48 {
                return None;
            }
            let bflags = read_u32_le(data, 8)?;
            let rect = read_rect_f32(data, 16)?;
            let (c0, a0) = argb_to_color(read_u32_le(data, 32)?);
            let (c1, a1) = argb_to_color(read_u32_le(data, 36)?);
            let mut off = 48usize;
            let transform = if (bflags & 0x02) != 0 {
                let m = read_matrix(data, off);
                off += 24;
                m
            } else {
                None
            };
            let mut stops = vec![(0.0, c0, a0), (1.0, c1, a1)];
            if (bflags & 0x04) != 0 && off + 4 <= data.len() {
                // PresetColors: PositionCount(4), Positions[n]*4, Colors[n]*4
                let n = (read_u32_le(data, off).unwrap_or(0) as usize).min(64);
                let pos_off = off + 4;
                let col_off = pos_off + n * 4;
                if n >= 2 && col_off + n * 4 <= data.len() {
                    stops.clear();
                    for i in 0..n {
                        let p = f64::from(read_f32_le(data, pos_off + i * 4).unwrap_or(0.0));
                        let (sc, sa) =
                            argb_to_color(read_u32_le(data, col_off + i * 4).unwrap_or(0));
                        stops.push((p.clamp(0.0, 1.0), sc, sa));
                    }
                }
            }
            Some(EmfPlusBrush::LinearGradient {
                rect,
                stops,
                transform,
            })
        }
        _ => None,
    }
}

fn parse_emfplus_pen(data: &[u8]) -> Option<EmfPlusPen> {
    // Version(4), Type(4), PenDataFlags(4), PenUnit(4), PenWidth(4), OptionalData..., BrushObject...
    if data.len() < 24 {
        return None;
    }
    let pflags = read_u32_le(data, 8)?;
    let width = f64::from(read_f32_le(data, 16)?);
    if !width.is_finite() {
        return None;
    }

    let mut off = 20usize;
    let mut cap = LineCap::Flat;
    let mut join = LineJoin::Miter;
    let mut miter_limit = 10.0;
    let mut dash_array = Vec::new();

    if (pflags & 0x0001) != 0 {
        off += 24; // Transform
    }
    if (pflags & 0x0002) != 0 {
        let sc = read_i32_le(data, off).unwrap_or(0);
        cap = match sc {
            1 => LineCap::Square,
            2 => LineCap::Round,
            _ => LineCap::Flat,
        };
        off += 4;
    }
    if (pflags & 0x0004) != 0 {
        off += 4; // EndCap
    }
    if (pflags & 0x0008) != 0 {
        let j = read_i32_le(data, off).unwrap_or(0);
        join = match j {
            1 => LineJoin::Bevel,
            2 => LineJoin::Round,
            _ => LineJoin::Miter,
        };
        off += 4;
    }
    if (pflags & 0x0010) != 0 {
        if let Some(ml) = read_f32_le(data, off)
            && ml.is_finite()
        {
            miter_limit = f64::from(ml).max(1.0);
        }
        off += 4;
    }
    if (pflags & 0x0020) != 0 {
        let ls = read_i32_le(data, off).unwrap_or(0);
        dash_array = match ls {
            1 => vec![6.0, 3.0],
            2 => vec![2.0, 2.0],
            3 => vec![6.0, 2.0, 2.0, 2.0],
            4 => vec![6.0, 2.0, 2.0, 2.0, 2.0, 2.0],
            _ => Vec::new(),
        };
        off += 4;
    }
    if (pflags & 0x0040) != 0 {
        off += 4; // DashedLineCap
    }
    if (pflags & 0x0080) != 0 {
        off += 4; // DashedLineOffset
    }
    if (pflags & 0x0100) != 0 {
        let cnt = (read_u32_le(data, off).unwrap_or(0) as usize).min(64);
        off += 4;
        dash_array.clear();
        for i in 0..cnt {
            if let Some(d) = read_f32_le(data, off + i * 4)
                && d.is_finite()
                && d > 0.0
            {
                dash_array.push(f64::from(d));
            }
        }
        off += cnt * 4;
    }
    if (pflags & 0x0200) != 0 {
        off += 4; // Alignment
    }
    if (pflags & 0x0400) != 0 {
        let cnt = (read_u32_le(data, off).unwrap_or(0) as usize).min(64);
        off += 4 + cnt * 4;
    }
    if (pflags & 0x0800) != 0 {
        let sz = read_u32_le(data, off).unwrap_or(0) as usize;
        off = off.saturating_add(4).saturating_add(sz);
    }
    if (pflags & 0x1000) != 0 {
        let sz = read_u32_le(data, off).unwrap_or(0) as usize;
        off = off.saturating_add(4).saturating_add(sz);
    }

    let brush = data
        .get(off..)
        .and_then(parse_emfplus_brush)
        .unwrap_or(EmfPlusBrush::Solid {
            color: ColorRef::BLACK,
            alpha: 1.0,
        });

    Some(EmfPlusPen {
        width,
        brush,
        dash_array,
        cap,
        join,
        miter_limit,
    })
}

fn parse_emfplus_path(data: &[u8], budget: &mut usize) -> Option<EmfPlusPath> {
    // Version(4), PathPointCount(4), PathPointFlags(4), PathPoints..., PathPointTypes...
    if data.len() < 12 {
        return None;
    }
    let count = read_u32_le(data, 4)? as usize;
    let pflags = read_u32_le(data, 8)? as u16;
    let compressed = (pflags & 0x4000) != 0;
    let relative = (pflags & 0x0800) != 0;
    let rle_types = (pflags & 0x1000) != 0;

    let remaining = MAX_EMFPLUS_POINTS.saturating_sub(*budget);
    let n = count.min(remaining);
    if n == 0 {
        return Some(EmfPlusPath { cmds: Vec::new() });
    }

    let mut pts = Vec::with_capacity(n.min(4096));
    let types_off = if relative {
        let mut off = 12usize;
        let mut cx = 0.0;
        let mut cy = 0.0;
        for _ in 0..n {
            let (dx, n1) = read_point_r_coord(data, off)?;
            let (dy, n2) = read_point_r_coord(data, n1)?;
            cx += dx;
            cy += dy;
            pts.push((cx, cy));
            off = n2;
        }
        off
    } else if compressed {
        for i in 0..n {
            let o = 12 + i * 4;
            pts.push((
                f64::from(read_i16_le(data, o)?),
                f64::from(read_i16_le(data, o + 2)?),
            ));
        }
        12 + n * 4
    } else {
        for i in 0..n {
            let o = 12 + i * 8;
            let x = f64::from(read_f32_le(data, o)?);
            let y = f64::from(read_f32_le(data, o + 4)?);
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            pts.push((x, y));
        }
        12 + n * 8
    };
    *budget = budget.saturating_add(pts.len());

    let mut types = Vec::with_capacity(pts.len());
    if rle_types {
        let mut off = types_off;
        while types.len() < pts.len() && off + 1 < data.len() {
            let run = (data[off] & 0x3F) as usize;
            let t = data[off + 1];
            off += 2;
            for _ in 0..run.max(1) {
                if types.len() >= pts.len() {
                    break;
                }
                types.push(t);
            }
        }
    } else if types_off + pts.len() <= data.len() {
        types.extend_from_slice(&data[types_off..types_off + pts.len()]);
    }
    if types.len() < pts.len() {
        types.resize(pts.len(), 1);
    }

    let mut cmds = Vec::with_capacity(pts.len());
    let mut i = 0usize;
    while i < pts.len() {
        let t = types[i];
        let kind = t & 0x0F;
        let close = (t & 0x80) != 0;
        match kind {
            0 => {
                cmds.push(PathCmd::MoveTo {
                    x: pts[i].0,
                    y: pts[i].1,
                });
                i += 1;
            }
            1 => {
                cmds.push(PathCmd::LineTo {
                    x: pts[i].0,
                    y: pts[i].1,
                });
                if close {
                    cmds.push(PathCmd::Close);
                }
                i += 1;
            }
            3 if i + 2 < pts.len() => {
                cmds.push(PathCmd::CurveTo {
                    x1: pts[i].0,
                    y1: pts[i].1,
                    x2: pts[i + 1].0,
                    y2: pts[i + 1].1,
                    x: pts[i + 2].0,
                    y: pts[i + 2].1,
                });
                if (types[i + 2] & 0x80) != 0 {
                    cmds.push(PathCmd::Close);
                }
                i += 3;
            }
            _ => {
                i += 1;
            }
        }
    }

    Some(EmfPlusPath { cmds })
}

fn parse_emfplus_region(data: &[u8]) -> Option<EmfPlusRegionNode> {
    // Version(4), RegionNodeCount(4), RegionNode...
    if data.len() < 12 {
        return None;
    }
    let (node, _) = parse_region_node(data, 8, 0)?;
    Some(node)
}

fn parse_region_node(data: &[u8], off: usize, depth: usize) -> Option<(EmfPlusRegionNode, usize)> {
    if depth > MAX_REGION_DEPTH || off + 4 > data.len() {
        return None;
    }
    let ntype = read_u32_le(data, off)?;
    let mut pos = off + 4;
    match ntype {
        1..=5 => {
            let (left, p1) = parse_region_node(data, pos, depth + 1)?;
            let (right, p2) = parse_region_node(data, p1, depth + 1)?;
            Some((
                EmfPlusRegionNode::Combine {
                    op: ntype,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                p2,
            ))
        }
        0x1000_0000 => {
            let (x, y, w, h) = read_rect_f32(data, pos)?;
            pos += 16;
            Some((EmfPlusRegionNode::Rect(x, y, w, h), pos))
        }
        0x1000_0001 => {
            let len = read_u32_le(data, pos)? as usize;
            pos += 4;
            let end = pos.checked_add(len)?;
            let slice = data.get(pos..end)?;
            let mut b = 0usize;
            let p = parse_emfplus_path(slice, &mut b)?;
            Some((EmfPlusRegionNode::Path(p.cmds), end))
        }
        0x1000_0002 => Some((EmfPlusRegionNode::Empty, pos)),
        0x1000_0003 => Some((EmfPlusRegionNode::Infinite, pos)),
        _ => None,
    }
}

fn eval_region_bounds(
    node: &EmfPlusRegionNode,
    m: Matrix2D,
    depth: usize,
) -> Option<(f64, f64, f64, f64)> {
    if depth > MAX_REGION_DEPTH {
        return None;
    }
    match node {
        EmfPlusRegionNode::Rect(x, y, w, h) => {
            let (x0, y0, x1, y1) = m.transform_rect_bounds(*x, *y, *x + *w, *y + *h);
            Some((x0, y0, x1 - x0, y1 - y0))
        }
        EmfPlusRegionNode::Path(cmds) => {
            let transformed = transform_cmds(cmds, m);
            path_bounding_box(&transformed)
        }
        EmfPlusRegionNode::Empty | EmfPlusRegionNode::Infinite => None,
        EmfPlusRegionNode::Combine { op, left, right } => {
            let lb = eval_region_bounds(left, m, depth + 1);
            let rb = eval_region_bounds(right, m, depth + 1);
            match (*op, lb, rb) {
                (1, Some((lx, ly, lw, lh)), Some((rx, ry, rw, rh))) => {
                    let x0 = lx.max(rx);
                    let y0 = ly.max(ry);
                    let x1 = (lx + lw).min(rx + rw);
                    let y1 = (ly + lh).min(ry + rh);
                    Some((x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)))
                }
                (2, Some((lx, ly, lw, lh)), Some((rx, ry, rw, rh))) => {
                    let x0 = lx.min(rx);
                    let y0 = ly.min(ry);
                    let x1 = (lx + lw).max(rx + rw);
                    let y1 = (ly + lh).max(ry + rh);
                    Some((x0, y0, x1 - x0, y1 - y0))
                }
                (_, a, b) => a.or(b),
            }
        }
    }
}

fn parse_emfplus_image(data: &[u8]) -> Option<EmfPlusImage> {
    // Version(4), Type(4): 1=Bitmap, 2=Metafile
    if data.len() < 12 {
        return None;
    }
    let img_type = read_u32_le(data, 4)?;
    match img_type {
        1 => {
            // Bitmap: Width(4), Height(4), Stride(4), PixelFormat(4), BitmapDataType(4), BitmapData[28..]
            if data.len() < 28 {
                return None;
            }
            let width = read_i32_le(data, 8)?;
            let height = read_i32_le(data, 12)?;
            let stride = read_i32_le(data, 16)?;
            let pixel_fmt = read_u32_le(data, 20)?;
            let data_type = read_u32_le(data, 24)?;
            let payload = &data[28..];
            if payload.len() > MAX_IMAGE_BYTES {
                return None;
            }
            if data_type == 1 {
                // Compressed bitmap (PNG, JPEG, GIF, BMP, TIFF)
                if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
                    return Some(EmfPlusImage::Encoded {
                        mime: "image/png".to_string(),
                        data_base64: b64,
                        width: f64::from(width.max(1)),
                        height: f64::from(height.max(1)),
                    });
                }
                if payload.starts_with(&[0xFF, 0xD8, 0xFF]) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
                    return Some(EmfPlusImage::Encoded {
                        mime: "image/jpeg".to_string(),
                        data_base64: b64,
                        width: f64::from(width.max(1)),
                        height: f64::from(height.max(1)),
                    });
                }
                if payload.starts_with(b"GIF8") {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
                    return Some(EmfPlusImage::Encoded {
                        mime: "image/gif".to_string(),
                        data_base64: b64,
                        width: f64::from(width.max(1)),
                        height: f64::from(height.max(1)),
                    });
                }
                if payload.starts_with(b"BM")
                    && payload.len() > 14
                    && let Some(dib) = decode_dib_contiguous(&payload[14..])
                    && let Some(b64) = dib.to_png_base64()
                {
                    return Some(EmfPlusImage::Encoded {
                        mime: "image/png".to_string(),
                        data_base64: b64,
                        width: f64::from(dib.width),
                        height: f64::from(dib.height),
                    });
                }
                None
            } else if data_type == 0 {
                // Raw pixel bitmap
                let w = u32::try_from(width).ok()?;
                let h = u32::try_from(height).ok()?;
                if w == 0 || h == 0 || w > 8192 || h > 8192 {
                    return None;
                }
                let bpp = ((pixel_fmt >> 8) & 0xFF) as usize;
                let row_stride = stride.unsigned_abs() as usize;
                let mut rgba = vec![255u8; (w as usize).checked_mul(h as usize)?.checked_mul(4)?];
                for y in 0..(h as usize) {
                    let src_row = y.checked_mul(row_stride)?;
                    for x in 0..(w as usize) {
                        let dst = (y * (w as usize) + x) * 4;
                        match bpp {
                            32 => {
                                let o = src_row + x * 4;
                                if o + 4 <= payload.len() {
                                    rgba[dst] = payload[o + 2];
                                    rgba[dst + 1] = payload[o + 1];
                                    rgba[dst + 2] = payload[o];
                                    rgba[dst + 3] = if (pixel_fmt & 0x0004_0000) != 0 {
                                        payload[o + 3]
                                    } else {
                                        255
                                    };
                                }
                            }
                            24 => {
                                let o = src_row + x * 3;
                                if o + 3 <= payload.len() {
                                    rgba[dst] = payload[o + 2];
                                    rgba[dst + 1] = payload[o + 1];
                                    rgba[dst + 2] = payload[o];
                                    rgba[dst + 3] = 255;
                                }
                            }
                            _ => return None,
                        }
                    }
                }
                let dib = DecodedDib {
                    width: w,
                    height: h,
                    rgba,
                };
                let b64 = dib.to_png_base64()?;
                Some(EmfPlusImage::Encoded {
                    mime: "image/png".to_string(),
                    data_base64: b64,
                    width: f64::from(w),
                    height: f64::from(h),
                })
            } else {
                None
            }
        }
        2 => {
            // Metafile: MetafileType(4), MetafileDataSize(4), MetafileData[16..]
            if data.len() < 16 {
                return None;
            }
            let mf_type = read_u32_le(data, 8)?;
            let mf_size = read_u32_le(data, 12)? as usize;
            let bytes = data
                .get(16..16 + mf_size.min(data.len().saturating_sub(16)))?
                .to_vec();
            let is_wmf = matches!(mf_type, 1 | 2);
            Some(EmfPlusImage::Metafile { bytes, is_wmf })
        }
        _ => None,
    }
}

fn parse_emfplus_font(data: &[u8]) -> Option<EmfPlusFont> {
    // Version(4), EmSize(4), SizeUnit(4), FontStyleFlags(4), Reserved(4), Length(4), FamilyName[24..]
    if data.len() < 24 {
        return None;
    }
    let em_size = f64::from(read_f32_le(data, 4)?);
    if !em_size.is_finite() {
        return None;
    }
    let size_unit = read_u32_le(data, 8)?;
    let style = read_u32_le(data, 12)?;
    let len = (read_u32_le(data, 20)? as usize).min(256);
    let name_bytes = data.get(24..24 + len.saturating_mul(2).min(data.len().saturating_sub(24)))?;
    let family = decode_utf16le(name_bytes, true);
    Some(EmfPlusFont {
        em_size: em_size.abs().max(1.0),
        size_unit,
        bold: (style & 0x01) != 0,
        italic: (style & 0x02) != 0,
        underline: (style & 0x04) != 0,
        strikeout: (style & 0x08) != 0,
        family: if family.trim().is_empty() {
            "sans-serif".to_string()
        } else {
            family
        },
    })
}

fn parse_emfplus_string_format(data: &[u8]) -> Option<EmfPlusStringFormat> {
    // Version(4), StringFormatFlags(4), Language(4), StringAlignment(4), LineAlign(4), ...
    if data.len() < 20 {
        return None;
    }
    Some(EmfPlusStringFormat {
        alignment: read_u32_le(data, 12)?,
        line_alignment: read_u32_le(data, 16)?,
    })
}

fn combine_mode_from_emfplus(c: u16) -> RegionCombineMode {
    match c {
        0 => RegionCombineMode::Copy,
        1 => RegionCombineMode::And,
        2 => RegionCombineMode::Or,
        3 => RegionCombineMode::Xor,
        4 => RegionCombineMode::Diff,
        _ => RegionCombineMode::And,
    }
}

fn transform_cmds(cmds: &[PathCmd], m: Matrix2D) -> Vec<PathCmd> {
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
