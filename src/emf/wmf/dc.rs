//! MS-WMF 16-bit playback engine: lowest-free-slot object table, DC stack,
//! all 8 mapping modes, clipping, vector drawing, text with `Dx` & charset decoding,
//! DIB/ROP3 raster blits, and `META_ESCAPE` handling (including embedded EMF reassembly).

use crate::emf::dib::{ROP3_BLACKNESS, ROP3_PATCOPY, ROP3_WHITENESS, decode_dib_contiguous};
use crate::emf::emf_parser;
use crate::emf::gdi::{
    ArcDirection, BkMode, GdiBrush, GdiDcStack, GdiDcState, GdiFont, GdiPalette, GdiPen, GdiRegion,
    LineCap, LineJoin, MapMode, PolyFillMode, Rop2, TextAlign, decode_gdi_bytes, read_i16_le,
    read_u16_le, read_u32_le,
};
use crate::emf::path::{
    ArcMode, PathEngine, ellipse_to_beziers, gdi_arc_path, rect_to_path, round_rect_to_beziers,
};
use crate::emf::render::{MetafileScene, PaintSink};
use crate::emf::wmf::records::*;
use crate::paint::PathCmd;
use crate::units::ColorRef;

/// WMF GDI object table entry.
#[derive(Debug, Clone)]
pub enum WmfObject {
    Pen(GdiPen),
    Brush(GdiBrush),
    Font(GdiFont),
    Palette(GdiPalette),
    Region(GdiRegion),
}

/// Stateful MS-WMF metafile playback engine.
pub struct WmfPlayer {
    pub dc: GdiDcState,
    pub stack: GdiDcStack,
    pub objects: Vec<Option<WmfObject>>,
    pub path: PathEngine,
    pub sink: PaintSink,
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
    base_org: (f64, f64),
    base_ext: (f64, f64),
    has_placeable_bounds: bool,
    embedded_emf_buf: Vec<u8>,
    embedded_emf_expected: usize,
    recursion_depth: u8,
}

impl WmfPlayer {
    pub fn new(
        dest_x: f64,
        dest_y: f64,
        dest_w: f64,
        dest_h: f64,
        initial_bounds: Option<(f64, f64, f64, f64)>,
        has_placeable_bounds: bool,
        recursion_depth: u8,
    ) -> Self {
        let mut dc = GdiDcState::default();
        let (ox, oy, ex, ey) = initial_bounds.unwrap_or((0.0, 0.0, 1000.0, 1000.0));
        dc.window_org = (ox, oy);
        dc.window_ext = (ex, ey);
        dc.has_window_ext = initial_bounds.is_some();
        dc.viewport_org = (0.0, 0.0);
        dc.viewport_ext = (ex, ey);
        dc.current_pos = (ox, oy);

        Self {
            dc,
            stack: GdiDcStack::new(),
            objects: Vec::new(),
            path: PathEngine::new(),
            sink: PaintSink::new(dest_x, dest_y, dest_w, dest_h),
            dest_x,
            dest_y,
            dest_w,
            dest_h,
            base_org: (ox, oy),
            base_ext: (ex, ey),
            has_placeable_bounds,
            embedded_emf_buf: Vec::new(),
            embedded_emf_expected: 0,
            recursion_depth,
        }
    }

    /// Insert an object into the lowest-numbered free (`None`) slot per `[MS-WMF]` rule.
    fn insert_object(&mut self, obj: WmfObject) {
        if let Some(slot) = self.objects.iter_mut().find(|s| s.is_none()) {
            *slot = Some(obj);
        } else if self.objects.len() < MAX_WMF_OBJECTS {
            self.objects.push(Some(obj));
        }
    }

    /// Map a logical WMF coordinate `(lx, ly)` to target output coordinates `(x, y)`.
    fn map_pt(&self, lx: f64, ly: f64) -> (f64, f64) {
        if self.dc.has_viewport_ext {
            // Full Window -> Viewport -> Device -> Target mapping
            let (psx, psy) = self.dc.page_scale();
            let dev_x = (lx - self.dc.window_org.0) * psx + self.dc.viewport_org.0;
            let dev_y = (ly - self.dc.window_org.1) * psy + self.dc.viewport_org.1;
            let frame_sx = if self.base_ext.0.abs() > 1e-6 {
                self.dest_w / self.base_ext.0
            } else {
                1.0
            };
            let frame_sy = if self.base_ext.1.abs() > 1e-6 {
                self.dest_h / self.base_ext.1
            } else {
                1.0
            };
            (
                self.dest_x + (dev_x - self.base_org.0) * frame_sx,
                self.dest_y + (dev_y - self.base_org.1) * frame_sy,
            )
        } else {
            // Direct Window -> Target mapping (standard WMF placeable & MM_ANISOTROPIC playback)
            let wx = if self.dc.window_ext.0.abs() > 1e-6 {
                self.dc.window_ext.0
            } else {
                self.base_ext.0.max(1.0)
            };
            let wy = if self.dc.window_ext.1.abs() > 1e-6 {
                self.dc.window_ext.1
            } else {
                self.base_ext.1.max(1.0)
            };
            let mut sx = self.dest_w / wx;
            let mut sy = self.dest_h / wy;
            if self.dc.map_mode == MapMode::Isotropic {
                let m = sx.abs().min(sy.abs());
                sx = m.copysign(sx);
                sy = m.copysign(sy);
            }
            let ox = self.dc.window_org.0;
            let oy = self.dc.window_org.1;
            let x = self.dest_x + (lx - ox) * sx + self.dc.viewport_org.0 * sx;
            let y = self.dest_y + (ly - oy) * sy + self.dc.viewport_org.1 * sy;
            (x, y)
        }
    }

    fn scale_xy(&self) -> (f64, f64) {
        let p0 = self.map_pt(0.0, 0.0);
        let px = self.map_pt(1.0, 0.0);
        let py = self.map_pt(0.0, 1.0);
        ((px.0 - p0.0).abs(), (py.1 - p0.1).abs())
    }

    fn stroke_scale(&self) -> f64 {
        let (sx, sy) = self.scale_xy();
        sx.min(sy).max(1e-6)
    }

    /// Execute all WMF records starting at `records_start`.
    pub fn play(&mut self, bytes: &[u8], records_start: usize) {
        let mut pos = records_start;
        let mut record_count = 0usize;

        while pos + 6 <= bytes.len() && record_count < MAX_WMF_RECORDS {
            record_count += 1;
            let rec_words = read_u32_le(bytes, pos).unwrap_or(0) as usize;
            let rec_fn = read_u16_le(bytes, pos + 4).unwrap_or(0);
            if rec_words < 3 {
                break;
            }
            let Some(rec_bytes) = rec_words.checked_mul(2) else {
                break;
            };
            if pos.checked_add(rec_bytes).is_none_or(|e| e > bytes.len()) {
                break;
            }
            let params = &bytes[pos + 6..pos + rec_bytes];

            if rec_fn == META_EOF {
                break;
            }

            self.dispatch(rec_fn, params);
            pos += rec_bytes;
        }
    }

    pub fn finish(self) -> MetafileScene {
        self.sink.finish()
    }

    fn dispatch(&mut self, rec_fn: u16, params: &[u8]) {
        match rec_fn {
            // ================================================================
            // Device Context State & Mapping Modes
            // ================================================================
            META_SAVEDC => {
                self.stack.save(&self.dc);
            }
            META_RESTOREDC => {
                if let Some(n) = read_i16_le(params, 0) {
                    self.stack.restore(i32::from(n), &mut self.dc);
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            META_SETMAPMODE => {
                if let Some(m) =
                    read_u16_le(params, 0).and_then(|v| MapMode::from_u32(u32::from(v)))
                {
                    let preserved_ext = self.dc.window_ext;
                    let preserved_flag = self.dc.has_window_ext;
                    self.dc.set_map_mode(m);
                    if self.has_placeable_bounds
                        && matches!(m, MapMode::Isotropic | MapMode::Anisotropic)
                    {
                        self.dc.window_ext = preserved_ext;
                        self.dc.has_window_ext = preserved_flag;
                    }
                }
            }
            META_SETWINDOWORG => {
                // WMF order: Y first, X second
                if let (Some(y), Some(x)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    self.dc.window_org = (f64::from(x), f64::from(y));
                }
            }
            META_SETWINDOWEXT => {
                // WMF order: height (Y) first, width (X) second
                if let (Some(ey), Some(ex)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    let fx = f64::from(ex);
                    let fy = f64::from(ey);
                    if fx.abs() > 1e-6 {
                        self.dc.window_ext.0 = fx;
                        self.dc.has_window_ext = true;
                    }
                    if fy.abs() > 1e-6 {
                        self.dc.window_ext.1 = fy;
                        self.dc.has_window_ext = true;
                    }
                }
            }
            META_OFFSETWINDOWORG => {
                if let (Some(dy), Some(dx)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    self.dc.window_org.0 += f64::from(dx);
                    self.dc.window_org.1 += f64::from(dy);
                }
            }
            META_SCALEWINDOWEXT => {
                // WMF order: yDenom, yNum, xDenom, xNum
                if let (Some(yd), Some(yn), Some(xd), Some(xn)) = (
                    read_i16_le(params, 0),
                    read_i16_le(params, 2),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                ) {
                    self.dc.scale_window_ext(
                        f64::from(xn),
                        f64::from(xd),
                        f64::from(yn),
                        f64::from(yd),
                    );
                }
            }
            META_SETVIEWPORTORG => {
                if let (Some(y), Some(x)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    self.dc.viewport_org = (f64::from(x), f64::from(y));
                }
            }
            META_SETVIEWPORTEXT => {
                if let (Some(ey), Some(ex)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    let fx = f64::from(ex);
                    let fy = f64::from(ey);
                    if fx.abs() > 1e-6 {
                        self.dc.viewport_ext.0 = fx;
                        self.dc.has_viewport_ext = true;
                    }
                    if fy.abs() > 1e-6 {
                        self.dc.viewport_ext.1 = fy;
                        self.dc.has_viewport_ext = true;
                    }
                }
            }
            META_OFFSETVIEWPORTORG => {
                if let (Some(dy), Some(dx)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    self.dc.viewport_org.0 += f64::from(dx);
                    self.dc.viewport_org.1 += f64::from(dy);
                }
            }
            META_SCALEVIEWPORTEXT => {
                if let (Some(yd), Some(yn), Some(xd), Some(xn)) = (
                    read_i16_le(params, 0),
                    read_i16_le(params, 2),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                ) {
                    self.dc.scale_viewport_ext(
                        f64::from(xn),
                        f64::from(xd),
                        f64::from(yn),
                        f64::from(yd),
                    );
                }
            }
            META_SETBKMODE => {
                if let Some(m) = read_u16_le(params, 0) {
                    self.dc.bk_mode = BkMode::from_u32(u32::from(m));
                }
            }
            META_SETBKCOLOR => {
                if let Some(c) = read_u32_le(params, 0) {
                    self.dc.bk_color = ColorRef::from_hwp_bgr(c);
                }
            }
            META_SETTEXTCOLOR => {
                if let Some(c) = read_u32_le(params, 0) {
                    self.dc.text_color = ColorRef::from_hwp_bgr(c);
                }
            }
            META_SETTEXTALIGN => {
                if let Some(a) = read_u16_le(params, 0) {
                    self.dc.text_align = TextAlign(u32::from(a));
                }
            }
            META_SETTEXTCHAREXTRA => {
                if let Some(e) = read_i16_le(params, 0) {
                    self.dc.text_char_extra = f64::from(e);
                }
            }
            META_SETTEXTJUSTIFICATION => {
                if let (Some(cnt), Some(extra)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    self.dc.text_break_count = i32::from(cnt);
                    self.dc.text_break_extra = f64::from(extra);
                }
            }
            META_SETPOLYFILLMODE => {
                if let Some(m) = read_u16_le(params, 0) {
                    self.dc.poly_fill_mode = PolyFillMode::from_u32(u32::from(m));
                }
            }
            META_SETROP2 => {
                if let Some(r) = read_u16_le(params, 0) {
                    self.dc.rop2 = Rop2(r);
                }
            }
            META_SETSTRETCHBLTMODE => {
                if let Some(m) = read_u16_le(params, 0) {
                    self.dc.stretch_blt_mode = u32::from(m);
                }
            }
            META_SETRELABS => {
                if let Some(m) = read_u16_le(params, 0) {
                    self.dc.rel_abs_mode = u32::from(m);
                }
            }
            META_SETLAYOUT => {
                if let Some(l) = read_u32_le(params, 0) {
                    self.dc.layout_rtl = (l & 1) != 0;
                }
            }
            META_SETMAPPERFLAGS | META_REALIZEPALETTE | META_ANIMATEPALETTE => {}

            // ================================================================
            // GDI Object Table Lifecycle (Lowest-Free-Slot)
            // ================================================================
            META_CREATEPENINDIRECT => {
                if let (Some(style), Some(wx), Some(col)) = (
                    read_u16_le(params, 0),
                    read_i16_le(params, 2),
                    read_u32_le(params, 6),
                ) {
                    let pen = GdiPen::from_gdi_style(
                        u32::from(style),
                        f64::from(wx.unsigned_abs()),
                        ColorRef::from_hwp_bgr(col),
                        Vec::new(),
                    );
                    self.insert_object(WmfObject::Pen(pen));
                }
            }
            META_CREATEBRUSHINDIRECT => {
                if let (Some(style), Some(col), Some(hatch)) = (
                    read_u16_le(params, 0),
                    read_u32_le(params, 2),
                    read_u16_le(params, 6),
                ) {
                    let brush = GdiBrush::from_log_brush(
                        u32::from(style),
                        ColorRef::from_hwp_bgr(col),
                        u32::from(hatch),
                    );
                    self.insert_object(WmfObject::Brush(brush));
                }
            }
            META_DIBCREATEPATTERNBRUSH => {
                // Style(2), ColorUsage(2), followed by DIB
                let brush = params
                    .get(4..)
                    .and_then(decode_dib_contiguous)
                    .map(|dib| GdiBrush::Pattern {
                        bitmap: dib.into_rgba_bitmap(),
                    })
                    .unwrap_or(GdiBrush::Null);
                self.insert_object(WmfObject::Brush(brush));
            }
            META_CREATEPATTERNBRUSH => {
                // Legacy Bitmap16 pattern brush; reserve object slot cleanly
                self.insert_object(WmfObject::Brush(GdiBrush::Null));
            }
            META_CREATEFONTINDIRECT => {
                let font = parse_wmf_font(params).unwrap_or_default();
                self.insert_object(WmfObject::Font(font));
            }
            META_CREATEPALETTE => {
                let mut entries = Vec::new();
                if let Some(cnt) = read_u16_le(params, 2) {
                    for i in 0..usize::from(cnt).min(256) {
                        let off = 4 + i * 4;
                        if off + 3 <= params.len() {
                            entries.push(ColorRef::rgb(
                                params[off],
                                params[off + 1],
                                params[off + 2],
                            ));
                        }
                    }
                }
                self.insert_object(WmfObject::Palette(GdiPalette { entries }));
            }
            META_CREATEREGION => {
                let rgn = parse_wmf_region(params).unwrap_or_default();
                self.insert_object(WmfObject::Region(rgn));
            }
            META_SELECTOBJECT => {
                if let Some(idx) = read_u16_le(params, 0).map(usize::from)
                    && let Some(Some(obj)) = self.objects.get(idx).cloned()
                {
                    match obj {
                        WmfObject::Pen(p) => self.dc.pen = p,
                        WmfObject::Brush(b) => self.dc.brush = b,
                        WmfObject::Font(f) => self.dc.font = f,
                        WmfObject::Palette(pal) => self.dc.palette = pal,
                        WmfObject::Region(rgn) => self.select_clip_region(&rgn),
                    }
                }
            }
            META_SELECTPALETTE => {
                if let Some(idx) = read_u16_le(params, 0).map(usize::from)
                    && let Some(Some(WmfObject::Palette(pal))) = self.objects.get(idx).cloned()
                {
                    self.dc.palette = pal;
                }
            }
            META_SETPALENTRIES => {
                if let (Some(start), Some(cnt)) = (read_u16_le(params, 0), read_u16_le(params, 2)) {
                    let s = usize::from(start);
                    let n = usize::from(cnt).min(256);
                    if self.dc.palette.entries.len() < s + n {
                        self.dc.palette.entries.resize(s + n, ColorRef::BLACK);
                    }
                    for i in 0..n {
                        let off = 4 + i * 4;
                        if off + 3 <= params.len() {
                            self.dc.palette.entries[s + i] =
                                ColorRef::rgb(params[off], params[off + 1], params[off + 2]);
                        }
                    }
                }
            }
            META_RESIZEPALETTE => {
                if let Some(n) = read_u16_le(params, 0) {
                    self.dc
                        .palette
                        .entries
                        .resize(usize::from(n).min(256), ColorRef::BLACK);
                }
            }
            META_DELETEOBJECT => {
                if let Some(idx) = read_u16_le(params, 0).map(usize::from)
                    && let Some(slot) = self.objects.get_mut(idx)
                {
                    *slot = None;
                }
            }

            // ================================================================
            // Clipping
            // ================================================================
            META_INTERSECTCLIPRECT => {
                // WMF order: bottom, right, top, left
                if let (Some(b), Some(r), Some(t), Some(l)) = (
                    read_i16_le(params, 0),
                    read_i16_le(params, 2),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                ) {
                    let (x0, y0) = self.map_pt(f64::from(l), f64::from(t));
                    let (x1, y1) = self.map_pt(f64::from(r), f64::from(b));
                    self.dc.clip.intersect_rect(
                        x0.min(x1),
                        y0.min(y1),
                        (x1 - x0).abs(),
                        (y1 - y0).abs(),
                    );
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            META_EXCLUDECLIPRECT => {
                if let (Some(b), Some(r), Some(t), Some(l)) = (
                    read_i16_le(params, 0),
                    read_i16_le(params, 2),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                ) {
                    let (x0, y0) = self.map_pt(f64::from(l), f64::from(t));
                    let (x1, y1) = self.map_pt(f64::from(r), f64::from(b));
                    self.dc.clip.exclude_rect(
                        x0.min(x1),
                        y0.min(y1),
                        (x1 - x0).abs(),
                        (y1 - y0).abs(),
                    );
                }
            }
            META_OFFSETCLIPRGN => {
                if let (Some(dy), Some(dx)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    let (sx, sy) = self.scale_xy();
                    self.dc.clip.offset(f64::from(dx) * sx, f64::from(dy) * sy);
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            META_SELECTCLIPREGION => {
                if let Some(idx) = read_u16_le(params, 0).map(usize::from) {
                    if let Some(Some(WmfObject::Region(rgn))) = self.objects.get(idx).cloned() {
                        self.select_clip_region(&rgn);
                    } else {
                        self.dc.clip.reset();
                        self.sink.sync_clip(&self.dc.clip);
                    }
                }
            }

            // ================================================================
            // Vector Drawing Primitives
            // ================================================================
            META_MOVETO => {
                if let (Some(y), Some(x)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
                    self.dc.current_pos = (f64::from(x), f64::from(y));
                    if self.path.is_active() {
                        let (mx, my) = self.map_pt(f64::from(x), f64::from(y));
                        self.path.move_to(mx, my);
                    }
                }
            }
            META_LINETO => {
                if let (Some(y), Some(x)) = (read_i16_le(params, 0), read_i16_le(params, 2)) {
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
            META_RECTANGLE => {
                if let (Some(b), Some(r), Some(t), Some(l)) = (
                    read_i16_le(params, 0),
                    read_i16_le(params, 2),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                ) {
                    let (x0, y0) = self.map_pt(f64::from(l), f64::from(t));
                    let (x1, y1) = self.map_pt(f64::from(r), f64::from(b));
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
                }
            }
            META_ROUNDRECT => {
                // WMF order: ellipse_h, ellipse_w, bottom, right, top, left
                if let (Some(eh), Some(ew), Some(b), Some(r), Some(t), Some(l)) = (
                    read_i16_le(params, 0),
                    read_i16_le(params, 2),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                    read_i16_le(params, 8),
                    read_i16_le(params, 10),
                ) {
                    let (x0, y0) = self.map_pt(f64::from(l), f64::from(t));
                    let (x1, y1) = self.map_pt(f64::from(r), f64::from(b));
                    let (sx, sy) = self.scale_xy();
                    let rx_corner = (f64::from(ew).abs() * sx) * 0.5;
                    let ry_corner = (f64::from(eh).abs() * sy) * 0.5;
                    let cmds = round_rect_to_beziers(
                        x0.min(x1),
                        y0.min(y1),
                        (x1 - x0).abs(),
                        (y1 - y0).abs(),
                        rx_corner,
                        ry_corner,
                    );
                    if self.path.is_active() {
                        self.path.extend_cmds(cmds);
                    } else {
                        let ss = self.stroke_scale();
                        self.sink.emit_path(cmds, &self.dc, ss, true, true);
                    }
                }
            }
            META_ELLIPSE => {
                if let (Some(b), Some(r), Some(t), Some(l)) = (
                    read_i16_le(params, 0),
                    read_i16_le(params, 2),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                ) {
                    let (x0, y0) = self.map_pt(f64::from(l), f64::from(t));
                    let (x1, y1) = self.map_pt(f64::from(r), f64::from(b));
                    let cx = (x0 + x1) * 0.5;
                    let cy = (y0 + y1) * 0.5;
                    let rx = (x1 - x0).abs() * 0.5;
                    let ry = (y1 - y0).abs() * 0.5;
                    if self.path.is_active() {
                        self.path.extend_cmds(ellipse_to_beziers(cx, cy, rx, ry));
                    } else {
                        let ss = self.stroke_scale();
                        self.sink.emit_ellipse(cx, cy, rx, ry, &self.dc, ss);
                    }
                }
            }
            META_ARC | META_CHORD | META_PIE => {
                // WMF order: y_end, x_end, y_start, x_start, bottom, right, top, left
                if params.len() >= 16 {
                    let ye = f64::from(read_i16_le(params, 0).unwrap_or(0));
                    let xe = f64::from(read_i16_le(params, 2).unwrap_or(0));
                    let ys = f64::from(read_i16_le(params, 4).unwrap_or(0));
                    let xs = f64::from(read_i16_le(params, 6).unwrap_or(0));
                    let b = f64::from(read_i16_le(params, 8).unwrap_or(0));
                    let r = f64::from(read_i16_le(params, 10).unwrap_or(0));
                    let t = f64::from(read_i16_le(params, 12).unwrap_or(0));
                    let l = f64::from(read_i16_le(params, 14).unwrap_or(0));

                    let (x0, y0) = self.map_pt(l, t);
                    let (x1, y1) = self.map_pt(r, b);
                    let start = self.map_pt(xs, ys);
                    let end = self.map_pt(xe, ye);
                    let mode = match rec_fn {
                        META_CHORD => ArcMode::Chord,
                        META_PIE => ArcMode::Pie,
                        _ => ArcMode::OpenArc,
                    };
                    let (cmds, _) = gdi_arc_path(
                        x0,
                        y0,
                        x1,
                        y1,
                        start,
                        end,
                        ArcDirection::CounterClockwise,
                        mode,
                        false,
                    );
                    if self.path.is_active() {
                        self.path.extend_cmds(cmds);
                    } else {
                        let do_fill = rec_fn != META_ARC;
                        let ss = self.stroke_scale();
                        self.sink.emit_path(cmds, &self.dc, ss, do_fill, true);
                    }
                }
            }
            META_POLYGON | META_POLYLINE => {
                if let Some(raw_cnt) = read_i16_le(params, 0) {
                    if raw_cnt <= 0 {
                        return;
                    }
                    let count = (raw_cnt as usize).min(MAX_WMF_VERTICES);
                    let mut cmds = Vec::with_capacity(count.min(1024) + 1);
                    for i in 0..count {
                        let off = 2 + i * 4;
                        if off + 4 > params.len() {
                            break;
                        }
                        let lx = f64::from(read_i16_le(params, off).unwrap_or(0));
                        let ly = f64::from(read_i16_le(params, off + 2).unwrap_or(0));
                        let (px, py) = self.map_pt(lx, ly);
                        if i == 0 {
                            cmds.push(PathCmd::MoveTo { x: px, y: py });
                        } else {
                            cmds.push(PathCmd::LineTo { x: px, y: py });
                        }
                    }
                    if rec_fn == META_POLYGON && !cmds.is_empty() {
                        cmds.push(PathCmd::Close);
                    }
                    if self.path.is_active() {
                        self.path.extend_cmds(cmds);
                    } else {
                        let ss = self.stroke_scale();
                        self.sink
                            .emit_path(cmds, &self.dc, ss, rec_fn == META_POLYGON, true);
                    }
                }
            }
            META_POLYPOLYGON => {
                if let Some(poly_cnt) = read_u16_le(params, 0).map(usize::from) {
                    let counts_end = 2usize.saturating_add(poly_cnt.saturating_mul(2));
                    if counts_end <= params.len() {
                        let mut pt_off = counts_end;
                        let mut all_cmds = Vec::new();
                        let mut total_pts = 0usize;
                        for p in 0..poly_cnt {
                            let cnt = read_u16_le(params, 2 + p * 2).unwrap_or(0) as usize;
                            for i in 0..cnt {
                                if pt_off + 4 > params.len() || total_pts >= MAX_WMF_VERTICES {
                                    break;
                                }
                                let lx = f64::from(read_i16_le(params, pt_off).unwrap_or(0));
                                let ly = f64::from(read_i16_le(params, pt_off + 2).unwrap_or(0));
                                pt_off += 4;
                                total_pts += 1;
                                let (px, py) = self.map_pt(lx, ly);
                                if i == 0 {
                                    all_cmds.push(PathCmd::MoveTo { x: px, y: py });
                                } else {
                                    all_cmds.push(PathCmd::LineTo { x: px, y: py });
                                }
                            }
                            if cnt > 0 {
                                all_cmds.push(PathCmd::Close);
                            }
                        }
                        if self.path.is_active() {
                            self.path.extend_cmds(all_cmds);
                        } else {
                            let ss = self.stroke_scale();
                            self.sink.emit_path(all_cmds, &self.dc, ss, true, true);
                        }
                    }
                }
            }
            META_SETPIXEL => {
                // WMF order: ColorRef(4), y(2), x(2)
                if let (Some(col), Some(y), Some(x)) = (
                    read_u32_le(params, 0),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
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
            META_FILLREGION => {
                // WMF order: regionIdx(2), brushIdx(2)
                if let (Some(r_idx), Some(b_idx)) = (
                    read_u16_le(params, 0).map(usize::from),
                    read_u16_le(params, 2).map(usize::from),
                ) && let Some(Some(WmfObject::Region(rgn))) = self.objects.get(r_idx).cloned()
                {
                    let mut tmp_dc = self.dc.clone();
                    if let Some(Some(WmfObject::Brush(br))) = self.objects.get(b_idx).cloned() {
                        tmp_dc.brush = br;
                    }
                    self.paint_region_rects(&rgn, &tmp_dc, true, false);
                }
            }
            META_FRAMEREGION => {
                // WMF order: regionIdx(2), brushIdx(2), height(2), width(2)
                if let (Some(r_idx), Some(b_idx), Some(_h), Some(w)) = (
                    read_u16_le(params, 0).map(usize::from),
                    read_u16_le(params, 2).map(usize::from),
                    read_i16_le(params, 4),
                    read_i16_le(params, 6),
                ) && let Some(Some(WmfObject::Region(rgn))) = self.objects.get(r_idx).cloned()
                {
                    let mut tmp_dc = self.dc.clone();
                    if let Some(Some(WmfObject::Brush(GdiBrush::Solid(c)))) =
                        self.objects.get(b_idx).cloned()
                    {
                        tmp_dc.pen = GdiPen::from_gdi_style(
                            0,
                            f64::from(w.unsigned_abs().max(1)),
                            c,
                            Vec::new(),
                        );
                    }
                    self.paint_region_rects(&rgn, &tmp_dc, false, true);
                }
            }
            META_PAINTREGION => {
                if let Some(r_idx) = read_u16_le(params, 0).map(usize::from)
                    && let Some(Some(WmfObject::Region(rgn))) = self.objects.get(r_idx).cloned()
                {
                    let tmp_dc = self.dc.clone();
                    self.paint_region_rects(&rgn, &tmp_dc, true, false);
                }
            }
            META_INVERTREGION => {
                if let Some(r_idx) = read_u16_le(params, 0).map(usize::from)
                    && let Some(Some(WmfObject::Region(rgn))) = self.objects.get(r_idx).cloned()
                {
                    let mut tmp_dc = self.dc.clone();
                    tmp_dc.brush = GdiBrush::Solid(ColorRef::rgb(128, 128, 128));
                    self.paint_region_rects(&rgn, &tmp_dc, true, false);
                }
            }
            META_FLOODFILL | META_EXTFLOODFILL => {
                // Vector playback cannot inspect arbitrary framebuffer pixels; skip cleanly.
            }

            // ================================================================
            // Text Opcodes (TextOut & ExtTextOut with Dx & Charset Decoding)
            // ================================================================
            META_TEXTOUT => self.handle_textout(params),
            META_EXTTEXTOUT => self.handle_exttextout(params),

            // ================================================================
            // Raster / DIB Blits & PatBlt
            // ================================================================
            META_PATBLT => self.handle_patblt(params),
            META_STRETCHDIB => self.handle_stretchdib(params),
            META_DIBSTRETCHBLT => self.handle_dibstretchblt(params),
            META_DIBBITBLT => self.handle_dibbitblt(params),
            META_SETDIBTODEV => self.handle_setdibtodev(params),
            META_BITBLT => self.handle_legacy_bitblt(params, false),
            META_STRETCHBLT => self.handle_legacy_bitblt(params, true),

            // ================================================================
            // Escape Records (Embedded EMF, Path/Cap/Join Escapes, MFCOMMENT)
            // ================================================================
            META_ESCAPE => self.handle_escape(params),

            _ => {}
        }
    }

    fn select_clip_region(&mut self, rgn: &GdiRegion) {
        if rgn.is_empty() {
            self.dc.clip.reset();
        } else {
            let (x0, y0) = self.map_pt(rgn.bounds.0, rgn.bounds.1);
            let (x1, y1) = self.map_pt(rgn.bounds.2, rgn.bounds.3);
            self.dc
                .clip
                .set_rect(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs());
        }
        self.sink.sync_clip(&self.dc.clip);
    }

    fn paint_region_rects(
        &mut self,
        rgn: &GdiRegion,
        dc: &GdiDcState,
        do_fill: bool,
        do_stroke: bool,
    ) {
        let ss = self.stroke_scale();
        for &(l, t, r, b) in &rgn.rects {
            let (x0, y0) = self.map_pt(l, t);
            let (x1, y1) = self.map_pt(r, b);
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

    fn handle_textout(&mut self, params: &[u8]) {
        // META_TEXTOUT: StringLength(i16), String(padded to even), YStart(i16), XStart(i16)
        let Some(raw_len) = read_i16_le(params, 0) else {
            return;
        };
        if raw_len <= 0 {
            return;
        }
        let str_len = raw_len as usize;
        let padded = str_len + (str_len & 1);
        let coord_off = 2usize.saturating_add(padded);
        if coord_off + 4 > params.len() {
            return;
        }
        let str_bytes = &params[2..2 + str_len];
        let y = f64::from(read_i16_le(params, coord_off).unwrap_or(0));
        let x = f64::from(read_i16_le(params, coord_off + 2).unwrap_or(0));

        let (lx, ly) = if self.dc.text_align.update_cp() {
            self.dc.current_pos
        } else {
            (x, y)
        };
        let (px, py) = self.map_pt(lx, ly);
        let (sx, sy) = self.scale_xy();
        let font_px = self.dc.font.logical_size() * sy;
        let text = decode_gdi_bytes(str_bytes, self.dc.font.charset);
        let adv_px = self.sink.emit_gdi_text(
            px, py, &text, &self.dc, font_px, 0.0, None, false, false, None,
        );
        if self.dc.text_align.update_cp() && sx > 1e-6 {
            self.dc.current_pos.0 += adv_px / sx;
        }
    }

    fn handle_exttextout(&mut self, params: &[u8]) {
        // META_EXTTEXTOUT: Y(i16), X(i16), StringLength(i16), fwOpts(u16),
        // [Rectangle(left, top, right, bottom as i16) if fwOpts & (ETO_OPAQUE|ETO_CLIPPED)],
        // String(str_len, padded to even), [Dx[str_len] as i16]
        if params.len() < 8 {
            return;
        }
        let y = f64::from(read_i16_le(params, 0).unwrap_or(0));
        let x = f64::from(read_i16_le(params, 2).unwrap_or(0));
        let raw_len = read_i16_le(params, 4).unwrap_or(0);
        let fw_opts = read_u16_le(params, 6).unwrap_or(0);
        if raw_len < 0 {
            return;
        }
        let str_len = raw_len as usize;
        let eto_opaque = (fw_opts & ETO_OPAQUE) != 0;
        let eto_clipped = (fw_opts & ETO_CLIPPED) != 0;

        let mut off = 8usize;
        let eto_rect = if (eto_opaque || eto_clipped) && off + 8 <= params.len() {
            // NOTE: In META_EXTTEXTOUT, Rectangle is stored in natural Rect order: Left, Top, Right, Bottom!
            let rl = f64::from(read_i16_le(params, off).unwrap_or(0));
            let rt = f64::from(read_i16_le(params, off + 2).unwrap_or(0));
            let rr = f64::from(read_i16_le(params, off + 4).unwrap_or(0));
            let rb = f64::from(read_i16_le(params, off + 6).unwrap_or(0));
            off += 8;
            let (rx0, ry0) = self.map_pt(rl, rt);
            let (rx1, ry1) = self.map_pt(rr, rb);
            Some((
                rx0.min(rx1),
                ry0.min(ry1),
                (rx1 - rx0).abs(),
                (ry1 - ry0).abs(),
            ))
        } else {
            None
        };

        let avail = params.len().saturating_sub(off);
        let actual_len = str_len.min(avail);
        let str_bytes = &params[off..off + actual_len];
        let padded = actual_len + (actual_len & 1);
        let dx_off = off + padded;

        let (sx, sy) = self.scale_xy();
        let mut dx_px = Vec::new();
        if actual_len > 0 && dx_off + actual_len * 2 <= params.len() {
            dx_px.reserve(actual_len);
            for i in 0..actual_len {
                let d = f64::from(read_i16_le(params, dx_off + i * 2).unwrap_or(0));
                dx_px.push(d * sx);
            }
        }

        let (lx, ly) = if self.dc.text_align.update_cp() {
            self.dc.current_pos
        } else {
            (x, y)
        };
        let (px, py) = self.map_pt(lx, ly);
        let font_px = self.dc.font.logical_size() * sy;
        let text = decode_gdi_bytes(str_bytes, self.dc.font.charset);
        let adv_px = self.sink.emit_gdi_text(
            px,
            py,
            &text,
            &self.dc,
            font_px,
            0.0,
            eto_rect,
            eto_opaque,
            eto_clipped,
            (!dx_px.is_empty()).then_some(dx_px.as_slice()),
        );
        if self.dc.text_align.update_cp() && sx > 1e-6 {
            self.dc.current_pos.0 += adv_px / sx;
        }
    }

    fn handle_patblt(&mut self, params: &[u8]) {
        // META_PATBLT: RasterOp(u32), Height(i16), Width(i16), YLeft(i16), XLeft(i16)
        if params.len() < 12 {
            return;
        }
        let rop = read_u32_le(params, 0).unwrap_or(0);
        let h = f64::from(read_i16_le(params, 4).unwrap_or(0));
        let w = f64::from(read_i16_le(params, 6).unwrap_or(0));
        let y = f64::from(read_i16_le(params, 8).unwrap_or(0));
        let x = f64::from(read_i16_le(params, 10).unwrap_or(0));
        let (x0, y0) = self.map_pt(x, y);
        let (x1, y1) = self.map_pt(x + w, y + h);
        self.emit_rop_fill(x0, y0, x1 - x0, y1 - y0, rop);
    }

    fn emit_rop_fill(&mut self, x: f64, y: f64, w: f64, h: f64, rop: u32) {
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

    fn handle_stretchdib(&mut self, params: &[u8]) {
        // META_STRETCHDIB: RasterOp(4), ColorUsage(2), SrcH(2), SrcW(2), YSrc(2), XSrc(2),
        // DestH(2), DestW(2), YDest(2), XDest(2), DIB... (offset 22)
        if params.len() < 22 {
            return;
        }
        let rop = read_u32_le(params, 0).unwrap_or(0);
        let src_h = i32::from(read_i16_le(params, 6).unwrap_or(0));
        let src_w = i32::from(read_i16_le(params, 8).unwrap_or(0));
        let y_src = i32::from(read_i16_le(params, 10).unwrap_or(0));
        let x_src = i32::from(read_i16_le(params, 12).unwrap_or(0));
        let dst_h = f64::from(read_i16_le(params, 14).unwrap_or(0));
        let dst_w = f64::from(read_i16_le(params, 16).unwrap_or(0));
        let y_dst = f64::from(read_i16_le(params, 18).unwrap_or(0));
        let x_dst = f64::from(read_i16_le(params, 20).unwrap_or(0));

        let (x0, y0) = self.map_pt(x_dst, y_dst);
        let (x1, y1) = self.map_pt(x_dst + dst_w, y_dst + dst_h);
        if matches!(rop, ROP3_BLACKNESS | ROP3_WHITENESS | ROP3_PATCOPY) {
            self.emit_rop_fill(x0, y0, x1 - x0, y1 - y0, rop);
            return;
        }
        if let Some(dib) = params.get(22..).and_then(decode_dib_contiguous) {
            let cropped = dib.crop(x_src, y_src, src_w, src_h);
            self.sink
                .emit_dib_rop3(x0, y0, x1 - x0, y1 - y0, rop, cropped, &self.dc.clip);
        }
    }

    fn handle_dibstretchblt(&mut self, params: &[u8]) {
        // META_DIBSTRETCHBLT: RasterOp(4), SrcH(2), SrcW(2), YSrc(2), XSrc(2),
        // DestH(2), DestW(2), YDest(2), XDest(2), [DIB at offset 20]
        if params.len() < 20 {
            return;
        }
        let rop = read_u32_le(params, 0).unwrap_or(0);
        let src_h = i32::from(read_i16_le(params, 4).unwrap_or(0));
        let src_w = i32::from(read_i16_le(params, 6).unwrap_or(0));
        let y_src = i32::from(read_i16_le(params, 8).unwrap_or(0));
        let x_src = i32::from(read_i16_le(params, 10).unwrap_or(0));
        let dst_h = f64::from(read_i16_le(params, 12).unwrap_or(0));
        let dst_w = f64::from(read_i16_le(params, 14).unwrap_or(0));
        let y_dst = f64::from(read_i16_le(params, 16).unwrap_or(0));
        let x_dst = f64::from(read_i16_le(params, 18).unwrap_or(0));

        let (x0, y0) = self.map_pt(x_dst, y_dst);
        let (x1, y1) = self.map_pt(x_dst + dst_w, y_dst + dst_h);
        if params.len() <= 22 || matches!(rop, ROP3_BLACKNESS | ROP3_WHITENESS | ROP3_PATCOPY) {
            self.emit_rop_fill(x0, y0, x1 - x0, y1 - y0, rop);
            return;
        }
        if let Some(dib) = params.get(20..).and_then(decode_dib_contiguous) {
            let cropped = dib.crop(x_src, y_src, src_w, src_h);
            self.sink
                .emit_dib_rop3(x0, y0, x1 - x0, y1 - y0, rop, cropped, &self.dc.clip);
        }
    }

    fn handle_dibbitblt(&mut self, params: &[u8]) {
        // META_DIBBITBLT: RasterOp(4), YSrc(2), XSrc(2), Height(2), Width(2), YDest(2), XDest(2), [DIB at 16]
        if params.len() < 16 {
            return;
        }
        let rop = read_u32_le(params, 0).unwrap_or(0);
        let y_src = i32::from(read_i16_le(params, 4).unwrap_or(0));
        let x_src = i32::from(read_i16_le(params, 6).unwrap_or(0));
        let h = f64::from(read_i16_le(params, 8).unwrap_or(0));
        let w = f64::from(read_i16_le(params, 10).unwrap_or(0));
        let y_dst = f64::from(read_i16_le(params, 12).unwrap_or(0));
        let x_dst = f64::from(read_i16_le(params, 14).unwrap_or(0));

        let (x0, y0) = self.map_pt(x_dst, y_dst);
        let (x1, y1) = self.map_pt(x_dst + w, y_dst + h);
        if params.len() <= 18 || matches!(rop, ROP3_BLACKNESS | ROP3_WHITENESS | ROP3_PATCOPY) {
            self.emit_rop_fill(x0, y0, x1 - x0, y1 - y0, rop);
            return;
        }
        if let Some(dib) = params.get(16..).and_then(decode_dib_contiguous) {
            let cropped = dib.crop(x_src, y_src, w.abs() as i32, h.abs() as i32);
            self.sink
                .emit_dib_rop3(x0, y0, x1 - x0, y1 - y0, rop, cropped, &self.dc.clip);
        }
    }

    fn handle_setdibtodev(&mut self, params: &[u8]) {
        // META_SETDIBTODEV: ColorUsage(2), ScanCount(2), StartScan(2), yDib(2), xDib(2),
        // Height(2), Width(2), YDest(2), XDest(2), DIB at offset 18
        if params.len() < 18 {
            return;
        }
        let y_src = i32::from(read_i16_le(params, 6).unwrap_or(0));
        let x_src = i32::from(read_i16_le(params, 8).unwrap_or(0));
        let h = f64::from(read_i16_le(params, 10).unwrap_or(0));
        let w = f64::from(read_i16_le(params, 12).unwrap_or(0));
        let y_dst = f64::from(read_i16_le(params, 14).unwrap_or(0));
        let x_dst = f64::from(read_i16_le(params, 16).unwrap_or(0));

        let (x0, y0) = self.map_pt(x_dst, y_dst);
        let (x1, y1) = self.map_pt(x_dst + w, y_dst + h);
        if let Some(dib) = params.get(18..).and_then(decode_dib_contiguous) {
            let cropped = dib.crop(x_src, y_src, w.abs() as i32, h.abs() as i32);
            self.sink
                .emit_decoded_dib_direct(x0, y0, x1 - x0, y1 - y0, &cropped, &self.dc.clip);
        }
    }

    fn handle_legacy_bitblt(&mut self, params: &[u8], is_stretch: bool) {
        let min_len = if is_stretch { 20 } else { 16 };
        if params.len() < min_len {
            return;
        }
        let rop = read_u32_le(params, 0).unwrap_or(0);
        let (h, w, y_dst, x_dst) = if is_stretch {
            (
                f64::from(read_i16_le(params, 12).unwrap_or(0)),
                f64::from(read_i16_le(params, 14).unwrap_or(0)),
                f64::from(read_i16_le(params, 16).unwrap_or(0)),
                f64::from(read_i16_le(params, 18).unwrap_or(0)),
            )
        } else {
            (
                f64::from(read_i16_le(params, 8).unwrap_or(0)),
                f64::from(read_i16_le(params, 10).unwrap_or(0)),
                f64::from(read_i16_le(params, 12).unwrap_or(0)),
                f64::from(read_i16_le(params, 14).unwrap_or(0)),
            )
        };
        let (x0, y0) = self.map_pt(x_dst, y_dst);
        let (x1, y1) = self.map_pt(x_dst + w, y_dst + h);
        self.emit_rop_fill(x0, y0, x1 - x0, y1 - y0, rop);
    }

    fn handle_escape(&mut self, params: &[u8]) {
        if params.len() < 4 {
            return;
        }
        let esc_fn = read_u16_le(params, 0).unwrap_or(0);
        let byte_count = read_u16_le(params, 2).unwrap_or(0) as usize;
        let payload = params
            .get(4..4 + byte_count.min(params.len().saturating_sub(4)))
            .unwrap_or(&[]);

        match esc_fn {
            ESCAPE_MFCOMMENT => {
                // Check for META_ESCAPE_ENHANCED_METAFILE ("WMFC" header, 30 bytes)
                if payload.len() >= 30
                    && read_u32_le(payload, 0) == Some(WMFC_COMMENT_SIGNATURE)
                    && self.recursion_depth < 8
                {
                    let total_size = read_u32_le(payload, 18).unwrap_or(0) as usize;
                    let chunk_size = read_u32_le(payload, 22).unwrap_or(0) as usize;
                    let remaining = read_u32_le(payload, 26).unwrap_or(0) as usize;
                    let data = payload
                        .get(30..30 + chunk_size.min(payload.len().saturating_sub(30)))
                        .unwrap_or(&[]);
                    if self.embedded_emf_buf.is_empty()
                        && total_size > 0
                        && total_size <= 16 * 1024 * 1024
                    {
                        self.embedded_emf_expected = total_size;
                    }
                    if self.embedded_emf_buf.len().saturating_add(data.len()) <= 16 * 1024 * 1024 {
                        self.embedded_emf_buf.extend_from_slice(data);
                    }
                    if remaining == 0 && !self.embedded_emf_buf.is_empty() {
                        let emf_bytes = std::mem::take(&mut self.embedded_emf_buf);
                        self.embedded_emf_expected = 0;
                        if let Ok(scene) = emf_parser::parse_emf_to_scene_with_depth(
                            &emf_bytes,
                            self.dest_x,
                            self.dest_y,
                            self.dest_w,
                            self.dest_h,
                            self.recursion_depth + 1,
                        ) && !scene.elements.is_empty()
                        {
                            self.sink.merge_scene(scene);
                        }
                    }
                }
            }
            ESCAPE_BEGIN_PATH => {
                let (cx, cy) = self.map_pt(self.dc.current_pos.0, self.dc.current_pos.1);
                self.path.begin_path((cx, cy));
            }
            ESCAPE_END_PATH => {
                self.path.end_path();
                if let Some(cmds) = self.path.take_frozen() {
                    let ss = self.stroke_scale();
                    self.sink.emit_path(cmds, &self.dc, ss, true, true);
                }
            }
            ESCAPE_CLIP_TO_PATH => {
                if let Some(cmds) = self.path.take_frozen() {
                    self.dc.clip.combine_path(
                        cmds,
                        self.dc.poly_fill_mode,
                        crate::emf::gdi::RegionCombineMode::And,
                    );
                    self.sink.sync_clip(&self.dc.clip);
                }
            }
            ESCAPE_SETLINECAP => {
                if let Some(cap) = read_i16_le(payload, 0) {
                    self.dc.pen.end_cap = match cap {
                        1 => LineCap::Round,
                        2 => LineCap::Square,
                        _ => LineCap::Flat,
                    };
                }
            }
            ESCAPE_SETLINEJOIN => {
                if let Some(join) = read_i16_le(payload, 0) {
                    self.dc.pen.line_join = match join {
                        1 => LineJoin::Round,
                        2 => LineJoin::Bevel,
                        _ => LineJoin::Miter,
                    };
                }
            }
            ESCAPE_SETMITERLIMIT => {
                if let Some(lim) = read_i16_le(payload, 0) {
                    self.dc.miter_limit = f64::from(lim).max(1.0);
                }
            }
            ESCAPE_NEWFRAME
            | ESCAPE_STARTDOC
            | ESCAPE_ENDDOC
            | ESCAPE_GETPHYSPAGESIZE
            | ESCAPE_QUERYDIBSUPPORT => {}
            _ => {}
        }
    }
}
