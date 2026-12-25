//! Clean-room PDF 1.4–1.7 content stream interpreter (ISO 32000-1 §8–§9).
//!
//! Tracks the complete graphics state stack (`q`/`Q`, `cm`, `gs`, stroke/fill color spaces
//! & colors, line width/cap/join/dash, clipping paths), full text state (`BT`/`ET`, `Tf`,
//! `Tc`/`Tw`/`Tz`/`TL`/`Tr`/`Ts`, `Tm`/`Td`/`TD`/`T*`, `Tj`/`TJ`/`'`/`"`), vector paths
//! (`m`/`l`/`c`/`v`/`y`/`re`/`h`/`S`/`s`/`f`/`F`/`f*`/`B`/`b`/`W`/`W*`/`n`), Form XObject
//! recursion (with `/Matrix`, `/BBox`, resource fallback, and cycle guard), and Image
//! XObjects + inline images (`DeviceRGB`, `DeviceGray`, `DeviceCMYK`, `Indexed`, `ICCBased`,
//! `Separation`, `/SMask`, `DCTDecode`, `JPXDecode`).

use crate::pdf_import::filters::decode_stream_bytes;
use crate::pdf_import::parser::{PdfDocument, PdfFontInfo, PdfLexer, PdfObj, PdfPageSpec};
use crate::units::ColorRef;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Maximum decoded pixels per single image (64M pixels) to prevent memory exhaustion.
const MAX_IMAGE_PIXELS: usize = 64_000_000;

/// Single positioned text run extracted from a PDF page content stream (top-down pt coordinates).
#[derive(Debug, Clone)]
pub struct PdfTextRun {
    pub x: f64,
    pub y_top: f64,
    pub width: f64,
    pub font_size: f64,
    pub bold: bool,
    pub italic: bool,
    pub color: ColorRef,
    pub text: String,
    pub font_name: String,
    /// Rotation angle in degrees (0.0 for normal horizontal left-to-right text).
    pub rotation_deg: f64,
    /// Text rise (`Ts`) in points (positive = superscript, negative = subscript).
    pub rise_pt: f64,
    /// Text rendering mode (`Tr`, 0 = fill, 3 = invisible).
    pub rendering_mode: u8,
}

/// Stroked (or thin-filled) line segment in top-down pt coordinates.
#[derive(Debug, Clone, Copy)]
pub struct PdfLineSegment {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub line_width: f64,
    pub color: ColorRef,
}

/// Filled axis-aligned rectangle in top-down pt coordinates.
#[derive(Debug, Clone, Copy)]
pub struct PdfFilledRect {
    pub x: f64,
    pub y_top: f64,
    pub width: f64,
    pub height: f64,
    pub color: ColorRef,
}

/// Extracted raster image XObject (or inline image) placed on a PDF page.
#[derive(Debug, Clone)]
pub struct PdfExtractedImage {
    pub x: f64,
    pub y_top: f64,
    pub width: f64,
    pub height: f64,
    pub ext: String,
    pub bytes: Vec<u8>,
}

/// Complete interpreted visual primitives of a single PDF page.
#[derive(Debug, Clone)]
pub struct PdfPageContent {
    pub page_width_pt: f64,
    pub page_height_pt: f64,
    pub text_runs: Vec<PdfTextRun>,
    pub line_segments: Vec<PdfLineSegment>,
    pub filled_rects: Vec<PdfFilledRect>,
    pub images: Vec<PdfExtractedImage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveColorSpace {
    Gray,
    Rgb,
    Cmyk,
}

#[derive(Debug, Clone)]
struct GraphicsState {
    ctm: [f64; 6],
    fill_color: ColorRef,
    stroke_color: ColorRef,
    fill_cs: ActiveColorSpace,
    stroke_cs: ActiveColorSpace,
    line_width: f64,
    line_cap: u8,
    line_join: u8,
    miter_limit: f64,
    font_key: String,
    font_size: f64,
    char_spacing: f64,
    word_spacing: f64,
    horiz_scale: f64,
    leading: f64,
    rise: f64,
    rendering_mode: u8,
    clip_bbox: Option<[f64; 4]>,
    has_non_rect_clip: bool,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            fill_color: ColorRef::BLACK,
            stroke_color: ColorRef::BLACK,
            fill_cs: ActiveColorSpace::Gray,
            stroke_cs: ActiveColorSpace::Gray,
            line_width: 1.0,
            line_cap: 0,
            line_join: 0,
            miter_limit: 10.0,
            font_key: String::new(),
            font_size: 10.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horiz_scale: 100.0,
            leading: 0.0,
            rise: 0.0,
            rendering_mode: 0,
            clip_bbox: None,
            has_non_rect_clip: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PathOp {
    MoveTo(f64, f64),
    LineTo(f64, f64),
    CurveTo(f64, f64, f64, f64, f64, f64),
    Rect(f64, f64, f64, f64),
    Close,
}

/// Interpret all content streams of a single `PdfPageSpec` into normalized page primitives.
pub fn interpret_page(doc: &PdfDocument, page: &PdfPageSpec) -> PdfPageContent {
    let [mb_x0, mb_y0, mb_x1, mb_y1] = page.media_box;
    let raw_w = (mb_x1 - mb_x0).abs().max(72.0);
    let raw_h = (mb_y1 - mb_y0).abs().max(72.0);
    let rot_norm = ((page.rotate % 360) + 360) % 360;
    let (page_width_pt, page_height_pt) = if rot_norm == 90 || rot_norm == 270 {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };

    let mut content = PdfPageContent {
        page_width_pt,
        page_height_pt,
        text_runs: Vec::new(),
        line_segments: Vec::new(),
        filled_rects: Vec::new(),
        images: Vec::new(),
    };

    let mut combined = Vec::new();
    for (idx, stream) in page.content_streams.iter().enumerate() {
        if idx > 0 {
            combined.push(b'\n');
        }
        combined.extend_from_slice(stream);
    }

    let mut interp = StreamInterpreter {
        doc,
        media_box: page.media_box,
        rotate: rot_norm,
        state: GraphicsState::default(),
        stack: Vec::new(),
        in_text: false,
        tm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        tlm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        path: Vec::new(),
        cur_pt: (0.0, 0.0),
        start_pt: (0.0, 0.0),
        pending_clip: false,
        active_xobjects: HashSet::new(),
        out: &mut content,
        max_ops: 8_000_000,
        ops_executed: 0,
    };

    interp.run_stream(&combined, &page.resources, 0);
    content
}

struct StreamInterpreter<'a> {
    doc: &'a PdfDocument,
    media_box: [f64; 4],
    rotate: i32,
    state: GraphicsState,
    stack: Vec<GraphicsState>,
    in_text: bool,
    tm: [f64; 6],
    tlm: [f64; 6],
    path: Vec<PathOp>,
    cur_pt: (f64, f64),
    start_pt: (f64, f64),
    pending_clip: bool,
    active_xobjects: HashSet<u32>,
    out: &'a mut PdfPageContent,
    max_ops: usize,
    ops_executed: usize,
}

impl<'a> StreamInterpreter<'a> {
    fn run_stream(&mut self, stream: &[u8], resources: &BTreeMap<String, PdfObj>, depth: usize) {
        if depth > 12 || stream.is_empty() {
            return;
        }
        let fonts = resolve_font_map(self.doc, resources);
        let xobjects = resolve_xobject_map(self.doc, resources);
        let extgstates = resolve_dict_map(self.doc, resources, "ExtGState");
        let colorspaces = resolve_dict_map(self.doc, resources, "ColorSpace");

        let mut lex = PdfLexer::new(stream, self.doc.max_stream_bytes);
        let mut operands: Vec<PdfObj> = Vec::with_capacity(16);

        loop {
            if self.ops_executed >= self.max_ops {
                break;
            }
            lex.skip_ws_and_comments();
            if lex.peek_byte().is_none() {
                break;
            }
            let pos_before = lex.pos();
            match lex.next_content_operand() {
                Ok(Some(obj)) => {
                    if operands.len() < 128 {
                        operands.push(obj);
                    }
                }
                Ok(None) => {
                    let Some(op) = lex.next_keyword() else {
                        if lex.pos() == pos_before {
                            break;
                        }
                        continue;
                    };
                    self.ops_executed += 1;
                    if op == "BI" {
                        self.handle_inline_image(stream, &mut lex);
                        operands.clear();
                        continue;
                    }
                    self.execute_operator(
                        &op,
                        &operands,
                        &fonts,
                        &xobjects,
                        &extgstates,
                        &colorspaces,
                        resources,
                        depth,
                    );
                    operands.clear();
                }
                Err(_) => {
                    operands.clear();
                    break;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_operator(
        &mut self,
        op: &str,
        args: &[PdfObj],
        fonts: &HashMap<String, PdfFontInfo>,
        xobjects: &HashMap<String, PdfObj>,
        extgstates: &HashMap<String, PdfObj>,
        colorspaces: &HashMap<String, PdfObj>,
        parent_resources: &BTreeMap<String, PdfObj>,
        depth: usize,
    ) {
        match op {
            // Graphics state stack
            "q" => {
                if self.stack.len() < 64 {
                    self.stack.push(self.state.clone());
                }
            }
            "Q" => {
                if let Some(prev) = self.stack.pop() {
                    self.state = prev;
                }
            }
            "cm" => {
                if let Some(m) = args_as_matrix(args) {
                    self.state.ctm = mat_mul(m, self.state.ctm);
                }
            }
            "w" => {
                if let Some(lw) = arg_f64(args, 0) {
                    self.state.line_width = lw.abs();
                }
            }
            "J" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.line_cap = (v.round() as i64).clamp(0, 2) as u8;
                }
            }
            "j" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.line_join = (v.round() as i64).clamp(0, 2) as u8;
                }
            }
            "M" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.miter_limit = v.max(1.0);
                }
            }
            "gs" => {
                if let Some(name) = args.first().and_then(PdfObj::as_name)
                    && let Some(gs_ref) = extgstates.get(name)
                    && let Some(gs_dict) = self.doc.resolve(gs_ref).and_then(PdfObj::as_dict)
                {
                    if let Some(lw) = gs_dict
                        .get("LW")
                        .and_then(|v| self.doc.resolve(v))
                        .and_then(PdfObj::as_f64)
                    {
                        self.state.line_width = lw.abs();
                    }
                    if let Some(font_arr) = gs_dict
                        .get("Font")
                        .and_then(|v| self.doc.resolve(v))
                        .and_then(PdfObj::as_array)
                        && font_arr.len() >= 2
                        && let Some(sz) = self.doc.resolve(&font_arr[1]).and_then(PdfObj::as_f64)
                    {
                        self.state.font_size = sz.abs();
                    }
                }
            }

            // Color spaces & colors
            "cs" => {
                if let Some(name) = args.first().and_then(PdfObj::as_name) {
                    self.state.fill_cs = resolve_active_cs(self.doc, name, colorspaces);
                }
            }
            "CS" => {
                if let Some(name) = args.first().and_then(PdfObj::as_name) {
                    self.state.stroke_cs = resolve_active_cs(self.doc, name, colorspaces);
                }
            }
            "rg" => {
                self.state.fill_cs = ActiveColorSpace::Rgb;
                if let (Some(r), Some(g), Some(b)) =
                    (arg_f64(args, 0), arg_f64(args, 1), arg_f64(args, 2))
                {
                    self.state.fill_color = rgb_from_f64(r, g, b);
                }
            }
            "RG" => {
                self.state.stroke_cs = ActiveColorSpace::Rgb;
                if let (Some(r), Some(g), Some(b)) =
                    (arg_f64(args, 0), arg_f64(args, 1), arg_f64(args, 2))
                {
                    self.state.stroke_color = rgb_from_f64(r, g, b);
                }
            }
            "g" => {
                self.state.fill_cs = ActiveColorSpace::Gray;
                if let Some(gray) = arg_f64(args, 0) {
                    self.state.fill_color = rgb_from_f64(gray, gray, gray);
                }
            }
            "G" => {
                self.state.stroke_cs = ActiveColorSpace::Gray;
                if let Some(gray) = arg_f64(args, 0) {
                    self.state.stroke_color = rgb_from_f64(gray, gray, gray);
                }
            }
            "k" => {
                self.state.fill_cs = ActiveColorSpace::Cmyk;
                if let (Some(c), Some(m), Some(y), Some(k)) = (
                    arg_f64(args, 0),
                    arg_f64(args, 1),
                    arg_f64(args, 2),
                    arg_f64(args, 3),
                ) {
                    self.state.fill_color = cmyk_to_rgb(c, m, y, k);
                }
            }
            "K" => {
                self.state.stroke_cs = ActiveColorSpace::Cmyk;
                if let (Some(c), Some(m), Some(y), Some(k)) = (
                    arg_f64(args, 0),
                    arg_f64(args, 1),
                    arg_f64(args, 2),
                    arg_f64(args, 3),
                ) {
                    self.state.stroke_color = cmyk_to_rgb(c, m, y, k);
                }
            }
            "sc" | "scn" => {
                if let Some(col) = color_from_sc_args(args, self.state.fill_cs) {
                    self.state.fill_color = col;
                }
            }
            "SC" | "SCN" => {
                if let Some(col) = color_from_sc_args(args, self.state.stroke_cs) {
                    self.state.stroke_color = col;
                }
            }

            // Text object operators
            "BT" => {
                self.in_text = true;
                self.tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                self.tlm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            }
            "ET" => {
                self.in_text = false;
            }
            "Tf" => {
                if let (Some(name), Some(size)) =
                    (args.first().and_then(PdfObj::as_name), arg_f64(args, 1))
                {
                    self.state.font_key = name.to_string();
                    self.state.font_size = size.abs();
                }
            }
            "Tc" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.char_spacing = v;
                }
            }
            "Tw" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.word_spacing = v;
                }
            }
            "Tz" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.horiz_scale = v.clamp(10.0, 1000.0);
                }
            }
            "TL" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.leading = v;
                }
            }
            "Tr" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.rendering_mode = (v.round() as i64).clamp(0, 7) as u8;
                }
            }
            "Ts" => {
                if let Some(v) = arg_f64(args, 0) {
                    self.state.rise = v;
                }
            }
            "Tm" => {
                if let Some(m) = args_as_matrix(args) {
                    self.tm = m;
                    self.tlm = m;
                }
            }
            "Td" => {
                if let (Some(tx), Some(ty)) = (arg_f64(args, 0), arg_f64(args, 1)) {
                    let tr = [1.0, 0.0, 0.0, 1.0, tx, ty];
                    self.tlm = mat_mul(tr, self.tlm);
                    self.tm = self.tlm;
                }
            }
            "TD" => {
                if let (Some(tx), Some(ty)) = (arg_f64(args, 0), arg_f64(args, 1)) {
                    self.state.leading = -ty;
                    let tr = [1.0, 0.0, 0.0, 1.0, tx, ty];
                    self.tlm = mat_mul(tr, self.tlm);
                    self.tm = self.tlm;
                }
            }
            "T*" => {
                let tr = [1.0, 0.0, 0.0, 1.0, 0.0, -self.state.leading];
                self.tlm = mat_mul(tr, self.tlm);
                self.tm = self.tlm;
            }
            "Tj" => {
                if let Some(raw) = args.first().and_then(PdfObj::as_bytes) {
                    self.emit_text_bytes(raw, fonts);
                }
            }
            "'" => {
                let tr = [1.0, 0.0, 0.0, 1.0, 0.0, -self.state.leading];
                self.tlm = mat_mul(tr, self.tlm);
                self.tm = self.tlm;
                if let Some(raw) = args.first().and_then(PdfObj::as_bytes) {
                    self.emit_text_bytes(raw, fonts);
                }
            }
            "\"" => {
                if let (Some(aw), Some(ac), Some(raw)) = (
                    arg_f64(args, 0),
                    arg_f64(args, 1),
                    args.get(2).and_then(PdfObj::as_bytes),
                ) {
                    self.state.word_spacing = aw;
                    self.state.char_spacing = ac;
                    let tr = [1.0, 0.0, 0.0, 1.0, 0.0, -self.state.leading];
                    self.tlm = mat_mul(tr, self.tlm);
                    self.tm = self.tlm;
                    self.emit_text_bytes(raw, fonts);
                }
            }
            "TJ" => {
                if let Some(arr) = args.first().and_then(PdfObj::as_array) {
                    self.emit_tj_array(arr, fonts);
                }
            }

            // Path construction operators
            "m" => {
                if let (Some(x), Some(y)) = (arg_f64(args, 0), arg_f64(args, 1)) {
                    self.path.push(PathOp::MoveTo(x, y));
                    self.cur_pt = (x, y);
                    self.start_pt = (x, y);
                }
            }
            "l" => {
                if let (Some(x), Some(y)) = (arg_f64(args, 0), arg_f64(args, 1)) {
                    self.path.push(PathOp::LineTo(x, y));
                    self.cur_pt = (x, y);
                }
            }
            "c" => {
                if let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    arg_f64(args, 0),
                    arg_f64(args, 1),
                    arg_f64(args, 2),
                    arg_f64(args, 3),
                    arg_f64(args, 4),
                    arg_f64(args, 5),
                ) {
                    self.path.push(PathOp::CurveTo(x1, y1, x2, y2, x3, y3));
                    self.cur_pt = (x3, y3);
                }
            }
            "v" => {
                if let (Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    arg_f64(args, 0),
                    arg_f64(args, 1),
                    arg_f64(args, 2),
                    arg_f64(args, 3),
                ) {
                    let (x1, y1) = self.cur_pt;
                    self.path.push(PathOp::CurveTo(x1, y1, x2, y2, x3, y3));
                    self.cur_pt = (x3, y3);
                }
            }
            "y" => {
                if let (Some(x1), Some(y1), Some(x3), Some(y3)) = (
                    arg_f64(args, 0),
                    arg_f64(args, 1),
                    arg_f64(args, 2),
                    arg_f64(args, 3),
                ) {
                    self.path.push(PathOp::CurveTo(x1, y1, x3, y3, x3, y3));
                    self.cur_pt = (x3, y3);
                }
            }
            "h" => {
                self.path.push(PathOp::Close);
                self.cur_pt = self.start_pt;
            }
            "re" => {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    arg_f64(args, 0),
                    arg_f64(args, 1),
                    arg_f64(args, 2),
                    arg_f64(args, 3),
                ) {
                    self.path.push(PathOp::Rect(x, y, w, h));
                    self.cur_pt = (x, y);
                    self.start_pt = (x, y);
                }
            }

            // Clipping path operators
            "W" | "W*" => {
                self.pending_clip = true;
            }

            // Path painting operators
            "S" => {
                self.apply_pending_clip();
                self.flush_path(false, true, false);
            }
            "s" => {
                self.apply_pending_clip();
                self.flush_path(false, true, true);
            }
            "f" | "F" | "f*" => {
                self.apply_pending_clip();
                self.flush_path(true, false, false);
            }
            "B" | "B*" => {
                self.apply_pending_clip();
                self.flush_path(true, true, false);
            }
            "b" | "b*" => {
                self.apply_pending_clip();
                self.flush_path(true, true, true);
            }
            "n" => {
                self.apply_pending_clip();
                self.path.clear();
            }

            // XObject invocation (`Do`)
            "Do" => {
                if let Some(name) = args.first().and_then(PdfObj::as_name)
                    && let Some(xobj_ref) = xobjects.get(name)
                {
                    self.handle_xobject(xobj_ref, parent_resources, depth);
                }
            }
            _ => {}
        }
    }

    fn apply_pending_clip(&mut self) {
        if !self.pending_clip {
            return;
        }
        self.pending_clip = false;
        if self.path.is_empty() {
            return;
        }
        let is_simple_rect = self.path.len() == 1 && matches!(self.path[0], PathOp::Rect(..));
        if !is_simple_rect {
            self.state.has_non_rect_clip = true;
        }
        if let Some(bbox) = self.compute_path_bbox() {
            self.state.clip_bbox = Some(match self.state.clip_bbox {
                Some(prev) => [
                    prev[0].max(bbox[0]),
                    prev[1].max(bbox[1]),
                    prev[2].min(bbox[2]),
                    prev[3].min(bbox[3]),
                ],
                None => bbox,
            });
        }
    }

    fn compute_path_bbox(&self) -> Option<[f64; 4]> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let ctm = self.state.ctm;
        let mut include = |x: f64, y: f64| {
            let (px, py) = transform_pt(ctm, x, y);
            let (tx, ty) = self.to_page_top_down(px, py);
            min_x = min_x.min(tx);
            max_x = max_x.max(tx);
            min_y = min_y.min(ty);
            max_y = max_y.max(ty);
        };
        for op in &self.path {
            match *op {
                PathOp::MoveTo(x, y) | PathOp::LineTo(x, y) => include(x, y),
                PathOp::CurveTo(x1, y1, x2, y2, x3, y3) => {
                    include(x1, y1);
                    include(x2, y2);
                    include(x3, y3);
                }
                PathOp::Rect(rx, ry, rw, rh) => {
                    include(rx, ry);
                    include(rx + rw, ry);
                    include(rx + rw, ry + rh);
                    include(rx, ry + rh);
                }
                PathOp::Close => {}
            }
        }
        if min_x.is_finite() {
            Some([min_x, min_y, max_x, max_y])
        } else {
            None
        }
    }

    fn emit_text_bytes(&mut self, raw: &[u8], fonts: &HashMap<String, PdfFontInfo>) {
        let default_font = PdfFontInfo::default();
        let font = fonts.get(&self.state.font_key).unwrap_or(&default_font);
        let (decoded, advance_text) = font.decode_and_advance(
            raw,
            self.state.font_size,
            self.state.horiz_scale,
            self.state.char_spacing,
            self.state.word_spacing,
        );
        if decoded.is_empty() {
            self.tm = mat_mul([1.0, 0.0, 0.0, 1.0, advance_text, 0.0], self.tm);
            return;
        }
        let trm = mat_mul(self.tm, self.state.ctm);
        let (px, py) = transform_pt(trm, 0.0, self.state.rise);
        let (x, y_top) = self.to_page_top_down(px, py);

        let scale_y = trm[2].hypot(trm[3]).max(trm[0].hypot(trm[1])).max(0.01);
        let eff_font_size = (self.state.font_size * scale_y).clamp(4.0, 144.0);
        let width_pt = (advance_text * trm[0].hypot(trm[1]).max(0.01)).abs();
        let rotation_deg = compute_text_rotation_deg(trm, self.rotate);

        self.out.text_runs.push(PdfTextRun {
            x,
            y_top,
            width: width_pt,
            font_size: eff_font_size,
            bold: font.bold,
            italic: font.italic,
            color: self.state.fill_color,
            text: decoded,
            font_name: if !font.base_font.is_empty() {
                font.clean_family_name().to_string()
            } else {
                self.state.font_key.clone()
            },
            rotation_deg,
            rise_pt: self.state.rise * scale_y,
            rendering_mode: self.state.rendering_mode,
        });

        self.tm = mat_mul([1.0, 0.0, 0.0, 1.0, advance_text, 0.0], self.tm);
    }

    fn emit_tj_array(&mut self, arr: &[PdfObj], fonts: &HashMap<String, PdfFontInfo>) {
        let default_font = PdfFontInfo::default();
        let font = fonts.get(&self.state.font_key).unwrap_or(&default_font);
        let space_thresh = -(font.widths.space_width_1000() * 0.62).clamp(150.0, 260.0);

        let mut buf = String::new();
        let mut run_start_tm = self.tm;
        let mut run_advance_text = 0.0f64;

        let flush = |this: &mut Self, text: &mut String, start_tm: [f64; 6], adv: f64| {
            if text.is_empty() {
                return;
            }
            let trm = mat_mul(start_tm, this.state.ctm);
            let (px, py) = transform_pt(trm, 0.0, this.state.rise);
            let (x, y_top) = this.to_page_top_down(px, py);
            let scale_y = trm[2].hypot(trm[3]).max(trm[0].hypot(trm[1])).max(0.01);
            let eff_font_size = (this.state.font_size * scale_y).clamp(4.0, 144.0);
            let width_pt = (adv * trm[0].hypot(trm[1]).max(0.01)).abs();
            let rotation_deg = compute_text_rotation_deg(trm, this.rotate);
            this.out.text_runs.push(PdfTextRun {
                x,
                y_top,
                width: width_pt,
                font_size: eff_font_size,
                bold: font.bold,
                italic: font.italic,
                color: this.state.fill_color,
                text: std::mem::take(text),
                font_name: if !font.base_font.is_empty() {
                    font.clean_family_name().to_string()
                } else {
                    this.state.font_key.clone()
                },
                rotation_deg,
                rise_pt: this.state.rise * scale_y,
                rendering_mode: this.state.rendering_mode,
            });
        };

        for item in arr {
            match item {
                PdfObj::String(raw) => {
                    if buf.is_empty() {
                        run_start_tm = self.tm;
                        run_advance_text = 0.0;
                    }
                    let (piece, adv) = font.decode_and_advance(
                        raw,
                        self.state.font_size,
                        self.state.horiz_scale,
                        self.state.char_spacing,
                        self.state.word_spacing,
                    );
                    buf.push_str(&piece);
                    run_advance_text += adv;
                    self.tm = mat_mul([1.0, 0.0, 0.0, 1.0, adv, 0.0], self.tm);
                }
                PdfObj::Int(_) | PdfObj::Real(_) => {
                    if let Some(adj) = item.as_f64() {
                        let dx = (-adj / 1000.0)
                            * self.state.font_size
                            * (self.state.horiz_scale / 100.0);
                        if adj < -1100.0 || adj > 800.0 {
                            flush(self, &mut buf, run_start_tm, run_advance_text);
                            self.tm = mat_mul([1.0, 0.0, 0.0, 1.0, dx, 0.0], self.tm);
                            run_start_tm = self.tm;
                            run_advance_text = 0.0;
                        } else {
                            if adj < space_thresh && !buf.is_empty() && !buf.ends_with(' ') {
                                buf.push(' ');
                            }
                            run_advance_text += dx;
                            self.tm = mat_mul([1.0, 0.0, 0.0, 1.0, dx, 0.0], self.tm);
                        }
                    }
                }
                _ => {}
            }
        }
        flush(self, &mut buf, run_start_tm, run_advance_text);
    }

    fn flush_path(&mut self, fill: bool, stroke: bool, close: bool) {
        let mut cur = (0.0f64, 0.0f64);
        let mut sub_start = (0.0f64, 0.0f64);
        let mut has_cur = false;
        let ops = std::mem::take(&mut self.path);
        let ctm = self.state.ctm;
        let lw = (self.state.line_width * ctm[0].hypot(ctm[1]).max(0.5)).max(0.25);

        // Track polygon vertices of current subpath so filled 4-vertex axis-aligned boxes
        // emitted via `m l l l h f` are captured as `PdfFilledRect` / thin `PdfLineSegment`!
        let mut subpath_pts: Vec<(f64, f64)> = Vec::new();
        let mut subpath_has_curve = false;

        let flush_filled_poly = |this: &mut Self, pts: &mut Vec<(f64, f64)>, has_curve: bool| {
            if fill && !has_curve && pts.len() >= 4 && pts.len() <= 5 {
                let mut td: Vec<(f64, f64)> = pts
                    .iter()
                    .map(|&(x, y)| {
                        let (px, py) = transform_pt(ctm, x, y);
                        this.to_page_top_down(px, py)
                    })
                    .collect();
                // Drop duplicate closing vertex if present
                if td.len() == 5 && (td[0].0 - td[4].0).hypot(td[0].1 - td[4].1) <= 0.5 {
                    td.pop();
                }
                if td.len() == 4
                    && let Some((min_x, min_y, max_x, max_y)) = axis_aligned_quad_bounds(&td)
                {
                    let w = max_x - min_x;
                    let h = max_y - min_y;
                    this.record_filled_rect(min_x, min_y, w, h);
                }
            }
            pts.clear();
        };

        for op in ops {
            match op {
                PathOp::MoveTo(x, y) => {
                    flush_filled_poly(self, &mut subpath_pts, subpath_has_curve);
                    subpath_has_curve = false;
                    subpath_pts.push((x, y));
                    cur = (x, y);
                    sub_start = (x, y);
                    has_cur = true;
                }
                PathOp::LineTo(x, y) => {
                    if stroke && has_cur {
                        let (p1x, p1y) = transform_pt(ctm, cur.0, cur.1);
                        let (p2x, p2y) = transform_pt(ctm, x, y);
                        let (tx1, ty1) = self.to_page_top_down(p1x, p1y);
                        let (tx2, ty2) = self.to_page_top_down(p2x, p2y);
                        self.out.line_segments.push(PdfLineSegment {
                            x1: tx1,
                            y1: ty1,
                            x2: tx2,
                            y2: ty2,
                            line_width: lw,
                            color: self.state.stroke_color,
                        });
                    }
                    subpath_pts.push((x, y));
                    cur = (x, y);
                    has_cur = true;
                }
                PathOp::CurveTo(x1, y1, x2, y2, x3, y3) => {
                    subpath_has_curve = true;
                    if stroke && has_cur {
                        // Flatten cubic Bezier into 4 polyline segments for fidelity vector paths
                        let p0 = cur;
                        let mut prev = p0;
                        for step in 1..=4 {
                            let t = f64::from(step) / 4.0;
                            let mt = 1.0 - t;
                            let bx = mt * mt * mt * p0.0
                                + 3.0 * mt * mt * t * x1
                                + 3.0 * mt * t * t * x2
                                + t * t * t * x3;
                            let by = mt * mt * mt * p0.1
                                + 3.0 * mt * mt * t * y1
                                + 3.0 * mt * t * t * y2
                                + t * t * t * y3;
                            let (p1x, p1y) = transform_pt(ctm, prev.0, prev.1);
                            let (p2x, p2y) = transform_pt(ctm, bx, by);
                            let (tx1, ty1) = self.to_page_top_down(p1x, p1y);
                            let (tx2, ty2) = self.to_page_top_down(p2x, p2y);
                            self.out.line_segments.push(PdfLineSegment {
                                x1: tx1,
                                y1: ty1,
                                x2: tx2,
                                y2: ty2,
                                line_width: lw,
                                color: self.state.stroke_color,
                            });
                            prev = (bx, by);
                        }
                    }
                    cur = (x3, y3);
                    has_cur = true;
                }
                PathOp::Close => {
                    if stroke && has_cur && (cur.0 - sub_start.0).hypot(cur.1 - sub_start.1) > 0.1 {
                        let (p1x, p1y) = transform_pt(ctm, cur.0, cur.1);
                        let (p2x, p2y) = transform_pt(ctm, sub_start.0, sub_start.1);
                        let (tx1, ty1) = self.to_page_top_down(p1x, p1y);
                        let (tx2, ty2) = self.to_page_top_down(p2x, p2y);
                        self.out.line_segments.push(PdfLineSegment {
                            x1: tx1,
                            y1: ty1,
                            x2: tx2,
                            y2: ty2,
                            line_width: lw,
                            color: self.state.stroke_color,
                        });
                    }
                    flush_filled_poly(self, &mut subpath_pts, subpath_has_curve);
                    subpath_has_curve = false;
                    cur = sub_start;
                }
                PathOp::Rect(rx, ry, rw, rh) => {
                    flush_filled_poly(self, &mut subpath_pts, subpath_has_curve);
                    subpath_has_curve = false;
                    let corners = [
                        transform_pt(ctm, rx, ry),
                        transform_pt(ctm, rx + rw, ry),
                        transform_pt(ctm, rx + rw, ry + rh),
                        transform_pt(ctm, rx, ry + rh),
                    ];
                    let td: Vec<(f64, f64)> = corners
                        .into_iter()
                        .map(|(px, py)| self.to_page_top_down(px, py))
                        .collect();
                    let min_x = td.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
                    let max_x = td.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
                    let min_y = td.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                    let max_y = td.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
                    let w = (max_x - min_x).abs();
                    let h = (max_y - min_y).abs();

                    if fill {
                        self.record_filled_rect(min_x, min_y, w, h);
                    }
                    if stroke {
                        for edge in [(0, 1), (1, 2), (2, 3), (3, 0)] {
                            self.out.line_segments.push(PdfLineSegment {
                                x1: td[edge.0].0,
                                y1: td[edge.0].1,
                                x2: td[edge.1].0,
                                y2: td[edge.1].1,
                                line_width: lw,
                                color: self.state.stroke_color,
                            });
                        }
                    }
                    cur = (rx, ry);
                    sub_start = (rx, ry);
                    has_cur = true;
                }
            }
        }

        flush_filled_poly(self, &mut subpath_pts, subpath_has_curve);

        if close && stroke && has_cur && (cur.0 - sub_start.0).hypot(cur.1 - sub_start.1) > 0.1 {
            let (p1x, p1y) = transform_pt(ctm, cur.0, cur.1);
            let (p2x, p2y) = transform_pt(ctm, sub_start.0, sub_start.1);
            let (tx1, ty1) = self.to_page_top_down(p1x, p1y);
            let (tx2, ty2) = self.to_page_top_down(p2x, p2y);
            self.out.line_segments.push(PdfLineSegment {
                x1: tx1,
                y1: ty1,
                x2: tx2,
                y2: ty2,
                line_width: lw,
                color: self.state.stroke_color,
            });
        }
    }

    fn record_filled_rect(&mut self, min_x: f64, min_y: f64, w: f64, h: f64) {
        self.out.filled_rects.push(PdfFilledRect {
            x: min_x,
            y_top: min_y,
            width: w,
            height: h,
            color: self.state.fill_color,
        });
        // Many PDF generators emit table borders as thin filled rectangles.
        if w >= 8.0 && h <= 3.5 {
            let ym = min_y + h * 0.5;
            self.out.line_segments.push(PdfLineSegment {
                x1: min_x,
                y1: ym,
                x2: min_x + w,
                y2: ym,
                line_width: h.max(0.5),
                color: self.state.fill_color,
            });
        } else if h >= 8.0 && w <= 3.5 {
            let xm = min_x + w * 0.5;
            self.out.line_segments.push(PdfLineSegment {
                x1: xm,
                y1: min_y,
                x2: xm,
                y2: min_y + h,
                line_width: w.max(0.5),
                color: self.state.fill_color,
            });
        }
    }

    fn handle_xobject(
        &mut self,
        xobj_ref: &PdfObj,
        parent_resources: &BTreeMap<String, PdfObj>,
        depth: usize,
    ) {
        let obj_id = xobj_ref.as_ref().map(|(n, _)| n);
        let Some(resolved) = self.doc.resolve(xobj_ref) else {
            return;
        };
        let Some(dict) = resolved.as_dict() else {
            return;
        };
        let subtype = dict.get("Subtype").and_then(PdfObj::as_name);

        match subtype {
            Some("Image") => {
                let (min_x, min_y, width, height) = self.unit_square_bounds();
                if let Some((ext, bytes)) = extract_image_xobject_bytes(self.doc, resolved) {
                    self.out.images.push(PdfExtractedImage {
                        x: min_x,
                        y_top: min_y,
                        width,
                        height,
                        ext,
                        bytes,
                    });
                }
            }
            Some("Form") => {
                if depth >= 12 {
                    return;
                }
                if let Some(id) = obj_id
                    && !self.active_xobjects.insert(id)
                {
                    return;
                }
                if let Ok(form_stream) = self.doc.decode_stream_obj(resolved) {
                    let saved_state = self.state.clone();
                    let saved_tm = self.tm;
                    let saved_tlm = self.tlm;
                    if let Some(mat_arr) = dict
                        .get("Matrix")
                        .and_then(|v| self.doc.resolve(v))
                        .and_then(PdfObj::as_array)
                        && let Some(m) = args_as_matrix(mat_arr)
                    {
                        self.state.ctm = mat_mul(m, self.state.ctm);
                    }
                    // Apply `/BBox` clipping bounds
                    if let Some([bx0, by0, bx1, by1]) = self.doc.extract_rect(dict.get("BBox")) {
                        let corners = [
                            transform_pt(self.state.ctm, bx0, by0),
                            transform_pt(self.state.ctm, bx1, by0),
                            transform_pt(self.state.ctm, bx1, by1),
                            transform_pt(self.state.ctm, bx0, by1),
                        ];
                        let td: Vec<(f64, f64)> = corners
                            .into_iter()
                            .map(|(px, py)| self.to_page_top_down(px, py))
                            .collect();
                        let b_min_x = td.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
                        let b_max_x = td.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
                        let b_min_y = td.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                        let b_max_y = td.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
                        self.state.clip_bbox = Some([b_min_x, b_min_y, b_max_x, b_max_y]);
                    }
                    let form_res = dict
                        .get("Resources")
                        .and_then(|v| self.doc.resolve(v))
                        .and_then(PdfObj::as_dict)
                        .cloned()
                        .unwrap_or_else(|| parent_resources.clone());
                    self.run_stream(&form_stream, &form_res, depth + 1);
                    self.state = saved_state;
                    self.tm = saved_tm;
                    self.tlm = saved_tlm;
                }
                if let Some(id) = obj_id {
                    self.active_xobjects.remove(&id);
                }
            }
            _ => {}
        }
    }

    fn handle_inline_image<'b>(&mut self, stream: &'b [u8], lex: &mut PdfLexer<'b>) {
        // Parse abbreviated inline image dictionary pairs up to `ID`
        let mut dict: BTreeMap<String, PdfObj> = BTreeMap::new();
        loop {
            lex.skip_ws_and_comments();
            if lex.peek_byte().is_none() {
                return;
            }
            let pos_before = lex.pos();
            if stream.get(pos_before..pos_before + 2) == Some(b"ID")
                && stream
                    .get(pos_before + 2)
                    .is_none_or(|b| b.is_ascii_whitespace())
            {
                let mut data_start = pos_before + 2;
                // ISO 32000-1 §8.9.7: single whitespace byte separates `ID` from image bytes
                if stream.get(data_start) == Some(&b'\r')
                    && stream.get(data_start + 1) == Some(&b'\n')
                {
                    data_start += 2;
                } else if stream
                    .get(data_start)
                    .is_some_and(|b| b.is_ascii_whitespace())
                {
                    data_start += 1;
                }

                // Locate `EI` delimited by whitespace
                let mut pos = data_start;
                let mut end_pos = stream.len();
                let mut after_ei = stream.len();
                while pos + 2 <= stream.len() {
                    if &stream[pos..pos + 2] == b"EI"
                        && (pos == data_start || stream[pos - 1].is_ascii_whitespace())
                        && stream.get(pos + 2).is_none_or(|b| b.is_ascii_whitespace())
                    {
                        end_pos = if pos > data_start && stream[pos - 1].is_ascii_whitespace() {
                            pos - 1
                        } else {
                            pos
                        };
                        after_ei = pos + 2;
                        break;
                    }
                    pos += 1;
                }
                *lex = PdfLexer::new_at(stream, after_ei, self.doc.max_stream_bytes);

                let raw = stream[data_start..end_pos].to_vec();
                let normalized = normalize_inline_image_dict(dict);
                let img_obj = PdfObj::Stream {
                    dict: normalized,
                    data: raw,
                };
                let (min_x, min_y, width, height) = self.unit_square_bounds();
                if let Some((ext, bytes)) = extract_image_xobject_bytes(self.doc, &img_obj) {
                    self.out.images.push(PdfExtractedImage {
                        x: min_x,
                        y_top: min_y,
                        width,
                        height,
                        ext,
                        bytes,
                    });
                }
                return;
            }

            if let Ok(Some(PdfObj::Name(key))) = lex.next_content_operand()
                && let Ok(Some(val)) = lex.next_content_operand()
            {
                dict.insert(key, val);
                continue;
            }
            if lex.pos() == pos_before {
                // Fallback skip to EI
                skip_inline_image(stream, lex);
                return;
            }
        }
    }

    fn unit_square_bounds(&self) -> (f64, f64, f64, f64) {
        let corners = [
            transform_pt(self.state.ctm, 0.0, 0.0),
            transform_pt(self.state.ctm, 1.0, 0.0),
            transform_pt(self.state.ctm, 1.0, 1.0),
            transform_pt(self.state.ctm, 0.0, 1.0),
        ];
        let td: Vec<(f64, f64)> = corners
            .into_iter()
            .map(|(px, py)| self.to_page_top_down(px, py))
            .collect();
        let min_x = td.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = td.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = td.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = td.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        let width = (max_x - min_x).abs().max(4.0);
        let height = (max_y - min_y).abs().max(4.0);
        (min_x, min_y, width, height)
    }

    fn to_page_top_down(&self, px: f64, py: f64) -> (f64, f64) {
        let [x0, y0, x1, y1] = self.media_box;
        match self.rotate {
            90 => (py - y0, px - x0),
            180 => (x1 - px, py - y0),
            270 => (y1 - py, x1 - px),
            _ => (px - x0, y1 - py),
        }
    }
}

fn compute_text_rotation_deg(trm: [f64; 6], page_rotate: i32) -> f64 {
    let base_deg = trm[1].atan2(trm[0]).to_degrees();
    let deg = (base_deg - f64::from(page_rotate)).rem_euclid(360.0);
    if deg > 180.0 { deg - 360.0 } else { deg }
}

fn axis_aligned_quad_bounds(pts: &[(f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    let min_x = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let max_x = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let min_y = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let max_y = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    let tol = 0.75;
    let all_on_corners = pts.iter().all(|&(x, y)| {
        ((x - min_x).abs() <= tol || (x - max_x).abs() <= tol)
            && ((y - min_y).abs() <= tol || (y - max_y).abs() <= tol)
    });
    if all_on_corners && (max_x - min_x) > 0.1 && (max_y - min_y) > 0.1 {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

fn normalize_inline_image_dict(raw: BTreeMap<String, PdfObj>) -> BTreeMap<String, PdfObj> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let full_key = match k.as_str() {
            "W" => "Width",
            "H" => "Height",
            "BPC" => "BitsPerComponent",
            "CS" => "ColorSpace",
            "F" => "Filter",
            "DP" => "DecodeParms",
            other => other,
        };
        let full_val = match (full_key, v) {
            ("ColorSpace", PdfObj::Name(n)) => PdfObj::Name(
                match n.as_str() {
                    "G" => "DeviceGray",
                    "RGB" => "DeviceRGB",
                    "CMYK" => "DeviceCMYK",
                    "I" => "Indexed",
                    other => other,
                }
                .to_string(),
            ),
            (_, other) => other,
        };
        out.insert(full_key.to_string(), full_val);
    }
    out
}

fn resolve_font_map(
    doc: &PdfDocument,
    resources: &BTreeMap<String, PdfObj>,
) -> HashMap<String, PdfFontInfo> {
    let mut map = HashMap::new();
    let Some(font_dict) = resources
        .get("Font")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)
    else {
        return map;
    };
    for (k, v) in font_dict {
        map.insert(k.clone(), doc.load_font_info(v));
    }
    map
}

fn resolve_xobject_map(
    doc: &PdfDocument,
    resources: &BTreeMap<String, PdfObj>,
) -> HashMap<String, PdfObj> {
    resolve_dict_map(doc, resources, "XObject")
}

fn resolve_dict_map(
    doc: &PdfDocument,
    resources: &BTreeMap<String, PdfObj>,
    key: &str,
) -> HashMap<String, PdfObj> {
    let mut map = HashMap::new();
    let Some(sub_dict) = resources
        .get(key)
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)
    else {
        return map;
    };
    for (k, v) in sub_dict {
        map.insert(k.clone(), v.clone());
    }
    map
}

fn resolve_active_cs(
    doc: &PdfDocument,
    name: &str,
    colorspaces: &HashMap<String, PdfObj>,
) -> ActiveColorSpace {
    match name {
        "DeviceGray" | "CalGray" => ActiveColorSpace::Gray,
        "DeviceRGB" | "CalRGB" => ActiveColorSpace::Rgb,
        "DeviceCMYK" => ActiveColorSpace::Cmyk,
        other => {
            if let Some(cs_obj) = colorspaces.get(other) {
                match resolve_colorspace_info(doc, Some(cs_obj)) {
                    ResolvedColorSpace::Gray => ActiveColorSpace::Gray,
                    ResolvedColorSpace::Cmyk => ActiveColorSpace::Cmyk,
                    _ => ActiveColorSpace::Rgb,
                }
            } else {
                ActiveColorSpace::Rgb
            }
        }
    }
}

fn color_from_sc_args(args: &[PdfObj], cs: ActiveColorSpace) -> Option<ColorRef> {
    let nums: Vec<f64> = args.iter().filter_map(PdfObj::as_f64).collect();
    match (cs, nums.len()) {
        (ActiveColorSpace::Cmyk, n) if n >= 4 => {
            Some(cmyk_to_rgb(nums[0], nums[1], nums[2], nums[3]))
        }
        (_, 4) => Some(cmyk_to_rgb(nums[0], nums[1], nums[2], nums[3])),
        (_, n) if n >= 3 => Some(rgb_from_f64(nums[0], nums[1], nums[2])),
        (_, 1) => Some(rgb_from_f64(nums[0], nums[0], nums[0])),
        _ => None,
    }
}

#[derive(Debug, Clone)]
enum ResolvedColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Indexed {
        base_components: usize,
        is_cmyk: bool,
        hival: usize,
        palette: Vec<u8>,
    },
}

/// Convert a PDF `/Subtype /Image` XObject into a standalone `.jpg`, `.jp2`, or `.png` payload.
fn extract_image_xobject_bytes(doc: &PdfDocument, xobj: &PdfObj) -> Option<(String, Vec<u8>)> {
    let PdfObj::Stream { dict, data } = xobj else {
        return None;
    };

    let last_filter: Option<&str> = match dict.get("Filter").and_then(|v| doc.resolve(v)) {
        Some(PdfObj::Name(n)) => Some(n.as_str()),
        Some(PdfObj::Array(arr)) => arr
            .last()
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name),
        _ => None,
    };

    let decoded = decode_stream_bytes(dict, data, doc, doc.max_stream_bytes).ok()?;
    if matches!(last_filter, Some("DCTDecode" | "DCT")) {
        return Some(("jpg".to_string(), decoded));
    }
    if matches!(last_filter, Some("JPXDecode" | "JPX")) {
        return Some(("jp2".to_string(), decoded));
    }
    if decoded.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(("png".to_string(), decoded));
    }
    if decoded.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("jpg".to_string(), decoded));
    }

    let width = dict
        .get("Width")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64)?
        .clamp(1, 16_384) as u32;
    let height = dict
        .get("Height")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64)?
        .clamp(1, 16_384) as u32;
    let bpc = dict
        .get("BitsPerComponent")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64)
        .unwrap_or(8) as usize;

    let pixel_count = (width as usize).checked_mul(height as usize)?;
    if pixel_count == 0 || pixel_count > MAX_IMAGE_PIXELS {
        return None;
    }

    let cs = resolve_colorspace_info(doc, dict.get("ColorSpace"));

    // Optional alpha channel from `/SMask` (with dimension-aware resampling if needed).
    let alpha_bytes: Option<Vec<u8>> = extract_smask_alpha(doc, dict, width, height);

    let mut png_out = Vec::new();
    match cs {
        ResolvedColorSpace::Indexed {
            base_components,
            is_cmyk,
            hival,
            palette,
        } => {
            let indices = unpack_samples_per_row(&decoded, width as usize, height as usize, 1, bpc);
            if indices.len() < pixel_count {
                return None;
            }
            let mut rgb = Vec::with_capacity(pixel_count * 3);
            for &raw_idx in &indices[..pixel_count] {
                let idx = (usize::from(raw_idx)).min(hival);
                let off = idx.saturating_mul(base_components);
                match base_components {
                    1 => {
                        let g = palette.get(off).copied().unwrap_or(0);
                        rgb.extend_from_slice(&[g, g, g]);
                    }
                    4 if is_cmyk => {
                        let c = f64::from(palette.get(off).copied().unwrap_or(0)) / 255.0;
                        let m = f64::from(palette.get(off + 1).copied().unwrap_or(0)) / 255.0;
                        let y = f64::from(palette.get(off + 2).copied().unwrap_or(0)) / 255.0;
                        let k = f64::from(palette.get(off + 3).copied().unwrap_or(0)) / 255.0;
                        let col = cmyk_to_rgb(c, m, y, k);
                        rgb.extend_from_slice(&[col.r, col.g, col.b]);
                    }
                    _ => {
                        let r = palette.get(off).copied().unwrap_or(0);
                        let g = palette.get(off + 1).copied().unwrap_or(0);
                        let b = palette.get(off + 2).copied().unwrap_or(0);
                        rgb.extend_from_slice(&[r, g, b]);
                    }
                }
            }
            encode_rgb_or_rgba_png(&mut png_out, width, height, &rgb, alpha_bytes.as_deref())?;
            Some(("png".to_string(), png_out))
        }
        ResolvedColorSpace::Gray => {
            let samples =
                unpack_and_scale_to_u8(&decoded, width as usize, height as usize, 1, bpc)?;
            if samples.len() < pixel_count {
                return None;
            }
            {
                let mut enc = png::Encoder::new(&mut png_out, width, height);
                enc.set_depth(png::BitDepth::Eight);
                if let Some(alpha) = alpha_bytes {
                    enc.set_color(png::ColorType::GrayscaleAlpha);
                    let mut ga = Vec::with_capacity(pixel_count * 2);
                    for i in 0..pixel_count {
                        ga.push(samples[i]);
                        ga.push(alpha[i]);
                    }
                    let mut writer = enc.write_header().ok()?;
                    writer.write_image_data(&ga).ok()?;
                } else {
                    enc.set_color(png::ColorType::Grayscale);
                    let mut writer = enc.write_header().ok()?;
                    writer.write_image_data(&samples[..pixel_count]).ok()?;
                }
            }
            Some(("png".to_string(), png_out))
        }
        ResolvedColorSpace::Cmyk => {
            let samples =
                unpack_and_scale_to_u8(&decoded, width as usize, height as usize, 4, bpc)?;
            if samples.len() < pixel_count * 4 {
                return None;
            }
            let mut rgb = Vec::with_capacity(pixel_count * 3);
            for i in 0..pixel_count {
                let c = f64::from(samples[i * 4]) / 255.0;
                let m = f64::from(samples[i * 4 + 1]) / 255.0;
                let y = f64::from(samples[i * 4 + 2]) / 255.0;
                let k = f64::from(samples[i * 4 + 3]) / 255.0;
                let col = cmyk_to_rgb(c, m, y, k);
                rgb.extend_from_slice(&[col.r, col.g, col.b]);
            }
            encode_rgb_or_rgba_png(&mut png_out, width, height, &rgb, alpha_bytes.as_deref())?;
            Some(("png".to_string(), png_out))
        }
        ResolvedColorSpace::Rgb => {
            let samples =
                unpack_and_scale_to_u8(&decoded, width as usize, height as usize, 3, bpc)?;
            if samples.len() < pixel_count * 3 {
                return None;
            }
            encode_rgb_or_rgba_png(
                &mut png_out,
                width,
                height,
                &samples[..pixel_count * 3],
                alpha_bytes.as_deref(),
            )?;
            Some(("png".to_string(), png_out))
        }
    }
}

fn encode_rgb_or_rgba_png(
    png_out: &mut Vec<u8>,
    width: u32,
    height: u32,
    rgb: &[u8],
    alpha: Option<&[u8]>,
) -> Option<()> {
    let pixel_count = (width as usize) * (height as usize);
    let mut enc = png::Encoder::new(png_out, width, height);
    enc.set_depth(png::BitDepth::Eight);
    if let Some(a) = alpha
        && a.len() >= pixel_count
    {
        enc.set_color(png::ColorType::Rgba);
        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for i in 0..pixel_count {
            rgba.push(rgb[i * 3]);
            rgba.push(rgb[i * 3 + 1]);
            rgba.push(rgb[i * 3 + 2]);
            rgba.push(a[i]);
        }
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    } else {
        enc.set_color(png::ColorType::Rgb);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(&rgb[..pixel_count * 3]).ok()?;
    }
    Some(())
}

fn extract_smask_alpha(
    doc: &PdfDocument,
    dict: &BTreeMap<String, PdfObj>,
    target_w: u32,
    target_h: u32,
) -> Option<Vec<u8>> {
    let smask_ref = dict.get("SMask")?;
    let smask_obj = doc.resolve(smask_ref)?;
    let smask_dict = smask_obj.as_dict()?;
    let sw = smask_dict
        .get("Width")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64)
        .unwrap_or(i64::from(target_w))
        .clamp(1, 16_384) as u32;
    let sh = smask_dict
        .get("Height")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64)
        .unwrap_or(i64::from(target_h))
        .clamp(1, 16_384) as u32;
    let sbpc = smask_dict
        .get("BitsPerComponent")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64)
        .unwrap_or(8) as usize;
    let raw = doc.decode_stream_obj(smask_obj).ok()?;
    let src = unpack_and_scale_to_u8(&raw, sw as usize, sh as usize, 1, sbpc)?;
    let target_pixels = (target_w as usize).checked_mul(target_h as usize)?;
    if sw == target_w && sh == target_h && src.len() >= target_pixels {
        return Some(src[..target_pixels].to_vec());
    }
    // Nearest-neighbor resize when SMask has different resolution than base image
    let mut resized = Vec::with_capacity(target_pixels);
    for y in 0..target_h as usize {
        let sy = (y * sh as usize) / (target_h as usize).max(1);
        for x in 0..target_w as usize {
            let sx = (x * sw as usize) / (target_w as usize).max(1);
            let val = src.get(sy * sw as usize + sx).copied().unwrap_or(255);
            resized.push(val);
        }
    }
    Some(resized)
}

fn unpack_samples_per_row(
    data: &[u8],
    width: usize,
    height: usize,
    components: usize,
    bpc: usize,
) -> Vec<u8> {
    let samples_per_row = width * components;
    if bpc == 8 {
        return data.to_vec();
    }
    if bpc == 16 {
        return data.as_chunks::<2>().0.iter().map(|c| c[0]).collect();
    }
    if !matches!(bpc, 1 | 2 | 4) {
        return Vec::new();
    }
    let row_bytes = (samples_per_row * bpc).div_ceil(8);
    let mask = (1u8 << bpc) - 1;
    let per_byte = 8 / bpc;
    let mut out = Vec::with_capacity(samples_per_row * height);
    for r in 0..height {
        let row_start = r * row_bytes;
        if row_start >= data.len() {
            break;
        }
        let row_slice = &data[row_start..(row_start + row_bytes).min(data.len())];
        let mut produced = 0usize;
        for &byte in row_slice {
            for s in 0..per_byte {
                if produced >= samples_per_row {
                    break;
                }
                let shift = 8 - (s + 1) * bpc;
                out.push((byte >> shift) & mask);
                produced += 1;
            }
        }
    }
    out
}

fn unpack_and_scale_to_u8(
    data: &[u8],
    width: usize,
    height: usize,
    components: usize,
    bpc: usize,
) -> Option<Vec<u8>> {
    if bpc == 8 {
        return Some(data.to_vec());
    }
    if bpc == 16 {
        return Some(data.as_chunks::<2>().0.iter().map(|c| c[0]).collect());
    }
    if !matches!(bpc, 1 | 2 | 4) {
        return None;
    }
    let max_val = (1u16 << bpc) - 1;
    let raw = unpack_samples_per_row(data, width, height, components, bpc);
    Some(
        raw.into_iter()
            .map(|v| ((u16::from(v) * 255) / max_val) as u8)
            .collect(),
    )
}

fn resolve_colorspace_info(doc: &PdfDocument, cs: Option<&PdfObj>) -> ResolvedColorSpace {
    let Some(obj) = cs.and_then(|v| doc.resolve(v)) else {
        return ResolvedColorSpace::Rgb;
    };
    match obj {
        PdfObj::Name(n) => match n.as_str() {
            "DeviceGray" | "CalGray" | "G" => ResolvedColorSpace::Gray,
            "DeviceCMYK" | "CMYK" => ResolvedColorSpace::Cmyk,
            _ => ResolvedColorSpace::Rgb,
        },
        PdfObj::Array(arr) => {
            let Some(first) = arr
                .first()
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_name)
            else {
                return ResolvedColorSpace::Rgb;
            };
            match first {
                "ICCBased" => {
                    if let Some(icc_dict) = arr
                        .get(1)
                        .and_then(|v| doc.resolve(v))
                        .and_then(PdfObj::as_dict)
                    {
                        match icc_dict
                            .get("N")
                            .and_then(|v| doc.resolve(v))
                            .and_then(PdfObj::as_i64)
                        {
                            Some(1) => ResolvedColorSpace::Gray,
                            Some(4) => ResolvedColorSpace::Cmyk,
                            _ => ResolvedColorSpace::Rgb,
                        }
                    } else {
                        ResolvedColorSpace::Rgb
                    }
                }
                "Indexed" | "I" => {
                    let base = resolve_colorspace_info(doc, arr.get(1));
                    let (base_components, is_cmyk) = match base {
                        ResolvedColorSpace::Gray => (1, false),
                        ResolvedColorSpace::Cmyk => (4, true),
                        _ => (3, false),
                    };
                    let hival = arr
                        .get(2)
                        .and_then(|v| doc.resolve(v))
                        .and_then(PdfObj::as_i64)
                        .unwrap_or(255)
                        .clamp(0, 255) as usize;
                    let palette = match arr.get(3).and_then(|v| doc.resolve(v)) {
                        Some(PdfObj::String(b)) => b.clone(),
                        Some(stm @ PdfObj::Stream { .. }) => {
                            doc.decode_stream_obj(stm).unwrap_or_default()
                        }
                        _ => Vec::new(),
                    };
                    ResolvedColorSpace::Indexed {
                        base_components,
                        is_cmyk,
                        hival,
                        palette,
                    }
                }
                "CalGray" | "Separation" => ResolvedColorSpace::Gray,
                "DeviceCMYK" => ResolvedColorSpace::Cmyk,
                _ => ResolvedColorSpace::Rgb,
            }
        }
        _ => ResolvedColorSpace::Rgb,
    }
}

fn skip_inline_image<'a>(stream: &'a [u8], lex: &mut PdfLexer<'a>) {
    let mut pos = lex.pos();
    while pos + 2 <= stream.len() {
        if &stream[pos..pos + 2] == b"EI"
            && (pos == 0 || stream[pos - 1].is_ascii_whitespace())
            && stream.get(pos + 2).is_none_or(|b| b.is_ascii_whitespace())
        {
            *lex = PdfLexer::new_at(stream, pos + 2, 0);
            return;
        }
        pos += 1;
    }
    *lex = PdfLexer::new_at(stream, stream.len(), 0);
}

fn arg_f64(args: &[PdfObj], idx: usize) -> Option<f64> {
    args.get(idx).and_then(PdfObj::as_f64)
}

fn args_as_matrix(args: &[PdfObj]) -> Option<[f64; 6]> {
    if args.len() < 6 {
        return None;
    }
    Some([
        args[0].as_f64()?,
        args[1].as_f64()?,
        args[2].as_f64()?,
        args[3].as_f64()?,
        args[4].as_f64()?,
        args[5].as_f64()?,
    ])
}

/// Concatenate 2D affine transforms: applies `lhs` first, then `rhs` (`p -> rhs(lhs(p))`).
fn mat_mul(lhs: [f64; 6], rhs: [f64; 6]) -> [f64; 6] {
    let [a, b, c, d, e, f] = lhs;
    let [ra, rb, rc, rd, re, rf] = rhs;
    [
        ra * a + rc * b,
        rb * a + rd * b,
        ra * c + rc * d,
        rb * c + rd * d,
        ra * e + rc * f + re,
        rb * e + rd * f + rf,
    ]
}

fn transform_pt(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn rgb_from_f64(r: f64, g: f64, b: f64) -> ColorRef {
    ColorRef::rgb(
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn cmyk_to_rgb(c: f64, m: f64, y: f64, k: f64) -> ColorRef {
    let c = c.clamp(0.0, 1.0);
    let m = m.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    let k = k.clamp(0.0, 1.0);
    rgb_from_f64(
        (1.0 - c) * (1.0 - k),
        (1.0 - m) * (1.0 - k),
        (1.0 - y) * (1.0 - k),
    )
}
