//! Clean-Room EPS / PostScript Vector Path Importer (`eps_subset`).
//!
//! Parses binary DOS EPS headers (`0xC5D0D3C6`), Adobe DSC `%%BoundingBox:` and
//! `%%HiResBoundingBox:` comments, and a clean-room subset of PostScript path, graphics-state,
//! color, and affine-transform operators directly into Paint IR v2 [`SceneLayerTree`].
//!
//! Supported PostScript operators:
//! - Path construction: `newpath`, `moveto`, `lineto`, `curveto`, `rmoveto`, `rlineto`,
//!   `rcurveto`, `arc`, `arcn`, `closepath`, `rectfill`, `rectstroke`
//! - Painting & clipping: `stroke`, `fill`, `eofill`, `clip`, `eoclip`
//! - Graphics state: `gsave`, `grestore`, `setlinewidth`, `setlinecap`, `setlinejoin`,
//!   `setmiterlimit`, `setdash`
//! - Coordinate transforms: `translate`, `scale`, `rotate`, `concat`
//! - Color spaces: `setrgbcolor`, `setgray`, `setcmykcolor`
//! - Basic stack/procedure helpers: `pop`, `dup`, `exch`, `clear`, `neg`, `add`, `sub`, `mul`,
//!   `div`, `def`, `bind`, `showpage`
//!
//! Clean-room implementation from public Adobe PostScript Language Reference Manual (PLRM) &
//! EPSF 3.0 specifications. 100% safe Rust and WASM-compatible.

use crate::error::{Hwp2xError, Result};
use crate::paint::{
    ClipShape, FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    SceneLayerTree, StrokeStyle, Transform2D, VectorPath,
};
use crate::units::RectPx;
use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// Binary DOS EPS header magic bytes (`0xC5 0xD0 0xD3 0xC6`).
pub const DOS_EPS_MAGIC: [u8; 4] = [0xC5, 0xD0, 0xD3, 0xC6];
/// Fixed byte length of the DOS EPS binary header (Adobe EPSF 3.0 §5.2).
pub const DOS_EPS_HEADER_LEN: usize = 30;
/// Maximum accepted EPS input size (16 MiB).
pub const MAX_EPS_BYTES: usize = 16 * 1024 * 1024;
/// Maximum PostScript tokens processed per document (DoS guard).
pub const MAX_EPS_TOKENS: usize = 250_000;
/// Maximum operand stack depth.
pub const MAX_OPERAND_STACK: usize = 4_096;
/// Maximum `gsave`/`grestore` nesting depth.
pub const MAX_GSTATE_DEPTH: usize = 64;
/// Maximum macro/procedure expansion depth.
pub const MAX_PROC_DEPTH: usize = 16;
/// Maximum path verbs per single path.
pub const MAX_EPS_PATH_VERBS: usize = 131_072;

/// Parsed 30-byte binary DOS EPS header (Adobe EPSF 3.0 §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosEpsHeader {
    pub ps_offset: u32,
    pub ps_length: u32,
    pub wmf_offset: u32,
    pub wmf_length: u32,
    pub tiff_offset: u32,
    pub tiff_length: u32,
    pub checksum: u16,
}

/// DSC bounding box in native PostScript points (`llx <= urx`, `lly <= ury`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EpsBoundingBox {
    pub llx: f64,
    pub lly: f64,
    pub urx: f64,
    pub ury: f64,
}

impl EpsBoundingBox {
    pub fn width(self) -> f64 {
        (self.urx - self.llx).max(0.0)
    }

    pub fn height(self) -> f64 {
        (self.ury - self.lly).max(0.0)
    }

    pub fn is_valid(self) -> bool {
        self.llx.is_finite()
            && self.lly.is_finite()
            && self.urx.is_finite()
            && self.ury.is_finite()
            && self.urx >= self.llx
            && self.ury >= self.lly
    }
}

/// Result of importing an EPS / PostScript vector graphic into Paint IR v2.
#[derive(Debug, Clone)]
pub struct EpsImportResult {
    pub tree: SceneLayerTree,
    pub bounding_box: EpsBoundingBox,
    pub hi_res_bounding_box: bool,
    pub dos_header: Option<DosEpsHeader>,
    pub title: Option<String>,
    pub creator: Option<String>,
    pub command_count: usize,
}

/// Returns `true` if `bytes` starts with the binary DOS EPS header (`0xC5D0D3C6`).
#[inline]
pub fn is_dos_eps(bytes: &[u8]) -> bool {
    bytes.len() >= DOS_EPS_HEADER_LEN && bytes[..4] == DOS_EPS_MAGIC
}

/// Returns `true` if `bytes` appears to be either a binary DOS EPS or an ASCII PostScript EPS.
pub fn is_eps(bytes: &[u8]) -> bool {
    if is_dos_eps(bytes) {
        return true;
    }
    let trimmed = strip_leading_bom_and_ws(bytes);
    trimmed.starts_with(b"%!")
}

/// Parse a 30-byte binary DOS EPS header (`0xC5D0D3C6`).
pub fn parse_dos_eps_header(bytes: &[u8]) -> Result<DosEpsHeader> {
    if bytes.len() < DOS_EPS_HEADER_LEN {
        return Err(Hwp2xError::InvalidFormat(
            "DOS EPS buffer shorter than 30-byte header".to_string(),
        ));
    }
    if bytes[..4] != DOS_EPS_MAGIC {
        return Err(Hwp2xError::InvalidFormat(
            "Invalid DOS EPS magic (expected 0xC5D0D3C6)".to_string(),
        ));
    }
    let read_u32 = |off: usize| -> u32 {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let hdr = DosEpsHeader {
        ps_offset: read_u32(4),
        ps_length: read_u32(8),
        wmf_offset: read_u32(12),
        wmf_length: read_u32(16),
        tiff_offset: read_u32(20),
        tiff_length: read_u32(24),
        checksum: u16::from_le_bytes([bytes[28], bytes[29]]),
    };
    let ps_start = hdr.ps_offset as usize;
    let ps_end = ps_start
        .checked_add(hdr.ps_length as usize)
        .ok_or_else(|| {
            Hwp2xError::InvalidFormat("DOS EPS PostScript range overflow".to_string())
        })?;
    if hdr.ps_length == 0 || ps_start < DOS_EPS_HEADER_LEN || ps_end > bytes.len() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "DOS EPS PostScript section [{ps_start}..{ps_end}] out of bounds (len={})",
            bytes.len()
        )));
    }
    Ok(hdr)
}

/// Extract the embedded PostScript byte slice from either a binary DOS EPS or plain ASCII EPS.
pub fn extract_eps_postscript(bytes: &[u8]) -> Result<(&[u8], Option<DosEpsHeader>)> {
    if bytes.is_empty() {
        return Err(Hwp2xError::InvalidFormat("Empty EPS input".to_string()));
    }
    if bytes.len() > MAX_EPS_BYTES {
        return Err(Hwp2xError::InvalidFormat(format!(
            "EPS input exceeds maximum size of {MAX_EPS_BYTES} bytes"
        )));
    }
    if is_dos_eps(bytes) {
        let hdr = parse_dos_eps_header(bytes)?;
        let start = hdr.ps_offset as usize;
        let end = start + hdr.ps_length as usize;
        Ok((&bytes[start..end], Some(hdr)))
    } else {
        Ok((strip_leading_bom_and_ws(bytes), None))
    }
}

/// Parse an EPS / PostScript byte stream (binary DOS EPS or ASCII EPS) into Paint IR v2.
pub fn import_eps_bytes(bytes: &[u8]) -> Result<EpsImportResult> {
    let (ps_bytes, dos_header) = extract_eps_postscript(bytes)?;
    // PostScript streams are ASCII-based (binary preview/comments outside ASCII are decoded lossily).
    let ps_text = String::from_utf8_lossy(ps_bytes);
    let mut result = import_eps_str(&ps_text)?;
    result.dos_header = dos_header;
    Ok(result)
}

/// Parse an ASCII EPS / PostScript string into a Paint IR v2 [`SceneLayerTree`].
pub fn import_eps_str(ps: &str) -> Result<EpsImportResult> {
    if ps.len() > MAX_EPS_BYTES {
        return Err(Hwp2xError::InvalidFormat(format!(
            "EPS text exceeds maximum size of {MAX_EPS_BYTES} bytes"
        )));
    }

    let dsc = parse_dsc_comments(ps);
    let tokens = tokenize_ps(ps)?;

    let mut interp = PsInterpreter::new();
    interp.exec_tokens(&tokens, 0)?;

    // Resolve final bounding box: HiResBoundingBox > BoundingBox > computed geometry > US Letter.
    let (bbox, hi_res) = if let Some(hr) = dsc.hi_res_bbox {
        (hr, true)
    } else if let Some(bb) = dsc.bbox {
        (bb, false)
    } else if let Some(computed) = interp.computed_ps_bounds() {
        (computed, false)
    } else {
        (
            EpsBoundingBox {
                llx: 0.0,
                lly: 0.0,
                urx: 612.0,
                ury: 792.0,
            },
            false,
        )
    };

    let width_px = bbox.width().max(1.0);
    let height_px = bbox.height().max(1.0);
    // Map PostScript Y-up `[llx..urx, lly..ury]` to Paint IR Y-down `[0..width, 0..height]`.
    let ps_to_paint = Transform2D {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: -1.0,
        e: -bbox.llx,
        f: bbox.ury,
    };

    let mut tree = SceneLayerTree::new(0, width_px, height_px);
    let mut command_count = 0usize;

    for draw in interp.draws {
        let paint_path = draw.path.transform(&ps_to_paint);
        if paint_path.is_empty() || !paint_path.is_finite() {
            continue;
        }
        let cmd = match draw.kind {
            DrawKind::Fill { fill_rule, color } => PaintCommand::FillPath {
                path: paint_path,
                fill_rule,
                brush: PaintBrush::Solid(color),
            },
            DrawKind::Stroke { style, color } => PaintCommand::StrokePath {
                path: paint_path,
                stroke: style,
                color,
            },
        };
        let mut node = crate::paint::LayerNode::leaf(vec![cmd]);
        for (clip_path, clip_rule) in draw.clips.iter().rev() {
            let transformed_clip = clip_path.transform(&ps_to_paint);
            if !transformed_clip.is_empty() && transformed_clip.is_finite() {
                node = crate::paint::LayerNode::Clip {
                    shape: ClipShape::VectorPath {
                        path: transformed_clip,
                        fill_rule: *clip_rule,
                    },
                    child: Box::new(node),
                };
            }
        }
        tree.push_node(PaintPlane::FlowContent, node);
        command_count += 1;
    }

    Ok(EpsImportResult {
        tree,
        bounding_box: bbox,
        hi_res_bounding_box: hi_res,
        dos_header: None,
        title: dsc.title,
        creator: dsc.creator,
        command_count,
    })
}

/// Build a valid binary DOS EPS wrapper around an ASCII PostScript payload (useful for testing
/// and packaging).
pub fn build_dos_eps(
    ps_bytes: &[u8],
    wmf_preview: Option<&[u8]>,
    tiff_preview: Option<&[u8]>,
) -> Vec<u8> {
    let ps_offset = DOS_EPS_HEADER_LEN as u32;
    let ps_length = ps_bytes.len() as u32;
    let mut cursor = ps_offset + ps_length;

    let (wmf_offset, wmf_length) = if let Some(w) = wmf_preview
        && !w.is_empty()
    {
        let off = cursor;
        cursor += w.len() as u32;
        (off, w.len() as u32)
    } else {
        (0, 0)
    };

    let (tiff_offset, tiff_length) = if let Some(t) = tiff_preview
        && !t.is_empty()
    {
        let off = cursor;
        cursor += t.len() as u32;
        (off, t.len() as u32)
    } else {
        (0, 0)
    };

    let mut out = Vec::with_capacity(cursor as usize);
    out.extend_from_slice(&DOS_EPS_MAGIC);
    out.extend_from_slice(&ps_offset.to_le_bytes());
    out.extend_from_slice(&ps_length.to_le_bytes());
    out.extend_from_slice(&wmf_offset.to_le_bytes());
    out.extend_from_slice(&wmf_length.to_le_bytes());
    out.extend_from_slice(&tiff_offset.to_le_bytes());
    out.extend_from_slice(&tiff_length.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(ps_bytes);
    if let Some(w) = wmf_preview {
        out.extend_from_slice(w);
    }
    if let Some(t) = tiff_preview {
        out.extend_from_slice(t);
    }
    out
}

#[derive(Default)]
struct DscMetadata {
    bbox: Option<EpsBoundingBox>,
    hi_res_bbox: Option<EpsBoundingBox>,
    title: Option<String>,
    creator: Option<String>,
}

fn parse_dsc_comments(ps: &str) -> DscMetadata {
    let mut meta = DscMetadata::default();
    for line in ps.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("%%HiResBoundingBox:") {
            if let Some(bb) = parse_bbox_numbers(rest) {
                meta.hi_res_bbox = Some(bb);
            }
        } else if let Some(rest) = trimmed.strip_prefix("%%BoundingBox:") {
            if let Some(bb) = parse_bbox_numbers(rest) {
                meta.bbox = Some(bb);
            }
        } else if let Some(rest) = trimmed.strip_prefix("%%Title:") {
            let v = rest.trim();
            if !v.is_empty() && meta.title.is_none() {
                meta.title = Some(v.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("%%Creator:") {
            let v = rest.trim();
            if !v.is_empty() && meta.creator.is_none() {
                meta.creator = Some(v.to_string());
            }
        }
    }
    meta
}

fn parse_bbox_numbers(rest: &str) -> Option<EpsBoundingBox> {
    let trimmed = rest.trim();
    if trimmed.starts_with("(atend)") {
        return None;
    }
    let mut nums = trimmed
        .split_whitespace()
        .take(4)
        .filter_map(|t| t.parse::<f64>().ok());
    let llx = nums.next()?;
    let lly = nums.next()?;
    let urx = nums.next()?;
    let ury = nums.next()?;
    let bb = EpsBoundingBox { llx, lly, urx, ury };
    bb.is_valid().then_some(bb)
}

fn strip_leading_bom_and_ws(mut bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes = &bytes[3..];
    }
    while let Some(&b) = bytes.first() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0C) {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    bytes
}

#[derive(Debug, Clone)]
enum PsToken {
    Number(f64),
    LiteralName(String),
    Operator(String),
    ArrayStart,
    ArrayEnd,
    Proc(Vec<PsToken>),
    StringLit,
}

#[derive(Debug, Clone)]
enum PsValue {
    Number(f64),
    Name(String),
    Array(Vec<PsValue>),
    Proc(Vec<PsToken>),
    Mark,
    Str,
}

impl PsValue {
    fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Number(v) if v.is_finite() => Some(v),
            _ => None,
        }
    }
}

fn tokenize_ps(input: &str) -> Result<Vec<PsToken>> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut total_tokens = 0usize;
    tokenize_ps_inner(bytes, &mut pos, &mut total_tokens, 0)
}

fn tokenize_ps_inner(
    bytes: &[u8],
    pos: &mut usize,
    total_tokens: &mut usize,
    proc_depth: usize,
) -> Result<Vec<PsToken>> {
    if proc_depth > MAX_PROC_DEPTH {
        return Err(Hwp2xError::InvalidFormat(
            "EPS procedure nesting depth exceeded".to_string(),
        ));
    }
    let mut out = Vec::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        // Skip whitespace.
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0C | 0x00) {
            *pos += 1;
            continue;
        }
        // Comments run to end of line.
        if b == b'%' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' && bytes[*pos] != b'\r' {
                *pos += 1;
            }
            continue;
        }
        *total_tokens += 1;
        if *total_tokens > MAX_EPS_TOKENS {
            return Err(Hwp2xError::InvalidFormat(format!(
                "EPS token count exceeds limit ({MAX_EPS_TOKENS})"
            )));
        }

        match b {
            b'[' => {
                *pos += 1;
                out.push(PsToken::ArrayStart);
            }
            b']' => {
                *pos += 1;
                out.push(PsToken::ArrayEnd);
            }
            b'{' => {
                *pos += 1;
                let inner = tokenize_ps_inner(bytes, pos, total_tokens, proc_depth + 1)?;
                out.push(PsToken::Proc(inner));
            }
            b'}' => {
                *pos += 1;
                if proc_depth > 0 {
                    return Ok(out);
                }
            }
            b'(' => {
                let _ = read_ps_string(bytes, pos);
                out.push(PsToken::StringLit);
            }
            b'<' => {
                if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'<' {
                    *pos += 2;
                    out.push(PsToken::Operator("<<".to_string()));
                } else {
                    *pos += 1;
                    while *pos < bytes.len() && bytes[*pos] != b'>' {
                        *pos += 1;
                    }
                    if *pos < bytes.len() {
                        *pos += 1;
                    }
                    out.push(PsToken::StringLit);
                }
            }
            b'>' => {
                if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'>' {
                    *pos += 2;
                    out.push(PsToken::Operator(">>".to_string()));
                } else {
                    *pos += 1;
                }
            }
            b'/' => {
                *pos += 1;
                if *pos < bytes.len() && bytes[*pos] == b'/' {
                    *pos += 1;
                }
                let start = *pos;
                while *pos < bytes.len() && !is_ps_delimiter(bytes[*pos]) {
                    *pos += 1;
                }
                let name = String::from_utf8_lossy(&bytes[start..*pos]).to_string();
                out.push(PsToken::LiteralName(name));
            }
            _ => {
                let start = *pos;
                while *pos < bytes.len() && !is_ps_delimiter(bytes[*pos]) {
                    *pos += 1;
                }
                let word = String::from_utf8_lossy(&bytes[start..*pos]);
                if let Some(num) = parse_ps_number(&word) {
                    out.push(PsToken::Number(num));
                } else {
                    out.push(PsToken::Operator(word.into_owned()));
                }
            }
        }
    }
    Ok(out)
}

#[inline]
fn is_ps_delimiter(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | 0x0C
            | 0x00
            | b'%'
            | b'('
            | b')'
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'/'
    )
}

fn read_ps_string(bytes: &[u8], pos: &mut usize) -> String {
    *pos += 1; // skip '('
    let mut depth = 1usize;
    let mut out = String::new();
    while *pos < bytes.len() && depth > 0 {
        let b = bytes[*pos];
        *pos += 1;
        match b {
            b'\\' => {
                if *pos < bytes.len() {
                    let esc = bytes[*pos];
                    *pos += 1;
                    match esc {
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'(' => out.push('('),
                        b')' => out.push(')'),
                        b'\\' => out.push('\\'),
                        b'\n' | b'\r' => {}
                        other => out.push(other as char),
                    }
                }
            }
            b'(' => {
                depth += 1;
                out.push('(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(')');
                }
            }
            other => out.push(other as char),
        }
    }
    out
}

fn parse_ps_number(word: &str) -> Option<f64> {
    // Support PostScript radix integers such as `16#FF`.
    if let Some((base_str, digits)) = word.split_once('#')
        && let Ok(base) = base_str.parse::<u32>()
        && (2..=36).contains(&base)
        && let Ok(val) = u64::from_str_radix(digits, base)
    {
        return Some(val as f64);
    }
    let val = word.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

#[derive(Debug, Clone)]
struct PsGState {
    ctm: Transform2D,
    color: PaintColor,
    line_width: f64,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f64,
    dash_array: Vec<f64>,
    dash_offset: f64,
    path: VectorPath,
    current_point: Option<(f64, f64)>,
    subpath_start: Option<(f64, f64)>,
    clips: Vec<(VectorPath, FillRule)>,
}

impl Default for PsGState {
    fn default() -> Self {
        Self {
            ctm: Transform2D::identity(),
            color: PaintColor::BLACK,
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            dash_array: Vec::new(),
            dash_offset: 0.0,
            path: VectorPath::new(),
            current_point: None,
            subpath_start: None,
            clips: Vec::new(),
        }
    }
}

enum DrawKind {
    Fill {
        fill_rule: FillRule,
        color: PaintColor,
    },
    Stroke {
        style: StrokeStyle,
        color: PaintColor,
    },
}

struct RecordedDraw {
    path: VectorPath,
    kind: DrawKind,
    clips: Vec<(VectorPath, FillRule)>,
}

struct PsInterpreter {
    stack: Vec<PsValue>,
    gstate: PsGState,
    gstack: Vec<PsGState>,
    dict: BTreeMap<String, PsValue>,
    draws: Vec<RecordedDraw>,
}

impl PsInterpreter {
    fn new() -> Self {
        Self {
            stack: Vec::new(),
            gstate: PsGState::default(),
            gstack: Vec::new(),
            dict: BTreeMap::new(),
            draws: Vec::new(),
        }
    }

    fn push(&mut self, val: PsValue) {
        if self.stack.len() < MAX_OPERAND_STACK {
            self.stack.push(val);
        }
    }

    fn pop_num(&mut self) -> Option<f64> {
        self.stack.pop()?.as_f64()
    }

    fn pop_n_nums<const N: usize>(&mut self) -> Option<[f64; N]> {
        if self.stack.len() < N {
            return None;
        }
        let start = self.stack.len() - N;
        let mut out = [0.0f64; N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.stack[start + i].as_f64()?;
        }
        self.stack.truncate(start);
        Some(out)
    }

    fn exec_tokens(&mut self, tokens: &[PsToken], depth: usize) -> Result<()> {
        if depth > MAX_PROC_DEPTH {
            return Ok(());
        }
        for tok in tokens {
            match tok {
                PsToken::Number(n) => self.push(PsValue::Number(*n)),
                PsToken::LiteralName(s) => self.push(PsValue::Name(s.clone())),
                PsToken::StringLit => self.push(PsValue::Str),
                PsToken::Proc(p) => self.push(PsValue::Proc(p.clone())),
                PsToken::ArrayStart => self.push(PsValue::Mark),
                PsToken::ArrayEnd => {
                    let mut items = Vec::new();
                    while let Some(v) = self.stack.pop() {
                        if matches!(v, PsValue::Mark) {
                            break;
                        }
                        items.push(v);
                    }
                    items.reverse();
                    self.push(PsValue::Array(items));
                }
                PsToken::Operator(op) => {
                    self.exec_operator(op, depth)?;
                }
            }
        }
        Ok(())
    }

    fn exec_operator(&mut self, op: &str, depth: usize) -> Result<()> {
        // User-defined dictionary aliases (e.g. `/m {moveto} bind def`) take precedence when defined.
        if let Some(bound) = self.dict.get(op).cloned() {
            match bound {
                PsValue::Proc(proc_tokens) => return self.exec_tokens(&proc_tokens, depth + 1),
                other => {
                    self.push(other);
                    return Ok(());
                }
            }
        }

        match op {
            // Path construction
            "newpath" => {
                self.gstate.path = VectorPath::new();
                self.gstate.current_point = None;
                self.gstate.subpath_start = None;
            }
            "moveto" => {
                if let Some([x, y]) = self.pop_n_nums::<2>() {
                    let (px, py) = self.gstate.ctm.transform_point(x, y);
                    if self.gstate.path.len() < MAX_EPS_PATH_VERBS {
                        self.gstate.path.move_to(px, py);
                    }
                    self.gstate.current_point = Some((px, py));
                    self.gstate.subpath_start = Some((px, py));
                }
            }
            "rmoveto" => {
                if let Some([dx, dy]) = self.pop_n_nums::<2>()
                    && let Some((cx, cy)) = self.gstate.current_point
                {
                    let (ddx, ddy) = dtransform(&self.gstate.ctm, dx, dy);
                    let (px, py) = (cx + ddx, cy + ddy);
                    if self.gstate.path.len() < MAX_EPS_PATH_VERBS {
                        self.gstate.path.move_to(px, py);
                    }
                    self.gstate.current_point = Some((px, py));
                    self.gstate.subpath_start = Some((px, py));
                }
            }
            "lineto" => {
                if let Some([x, y]) = self.pop_n_nums::<2>() {
                    let (px, py) = self.gstate.ctm.transform_point(x, y);
                    if self.gstate.path.len() < MAX_EPS_PATH_VERBS {
                        if self.gstate.current_point.is_none() {
                            self.gstate.path.move_to(px, py);
                            self.gstate.subpath_start = Some((px, py));
                        } else {
                            self.gstate.path.line_to(px, py);
                        }
                    }
                    self.gstate.current_point = Some((px, py));
                }
            }
            "rlineto" => {
                if let Some([dx, dy]) = self.pop_n_nums::<2>()
                    && let Some((cx, cy)) = self.gstate.current_point
                {
                    let (ddx, ddy) = dtransform(&self.gstate.ctm, dx, dy);
                    let (px, py) = (cx + ddx, cy + ddy);
                    if self.gstate.path.len() < MAX_EPS_PATH_VERBS {
                        self.gstate.path.line_to(px, py);
                    }
                    self.gstate.current_point = Some((px, py));
                }
            }
            "curveto" => {
                if let Some([x1, y1, x2, y2, x3, y3]) = self.pop_n_nums::<6>() {
                    let p1 = self.gstate.ctm.transform_point(x1, y1);
                    let p2 = self.gstate.ctm.transform_point(x2, y2);
                    let p3 = self.gstate.ctm.transform_point(x3, y3);
                    if self.gstate.path.len() < MAX_EPS_PATH_VERBS {
                        if self.gstate.current_point.is_none() {
                            self.gstate.path.move_to(p1.0, p1.1);
                            self.gstate.subpath_start = Some(p1);
                        }
                        self.gstate
                            .path
                            .cubic_to(p1.0, p1.1, p2.0, p2.1, p3.0, p3.1);
                    }
                    self.gstate.current_point = Some(p3);
                }
            }
            "rcurveto" => {
                if let Some([dx1, dy1, dx2, dy2, dx3, dy3]) = self.pop_n_nums::<6>()
                    && let Some((cx, cy)) = self.gstate.current_point
                {
                    let (ddx1, ddy1) = dtransform(&self.gstate.ctm, dx1, dy1);
                    let (ddx2, ddy2) = dtransform(&self.gstate.ctm, dx2, dy2);
                    let (ddx3, ddy3) = dtransform(&self.gstate.ctm, dx3, dy3);
                    let p1 = (cx + ddx1, cy + ddy1);
                    let p2 = (cx + ddx2, cy + ddy2);
                    let p3 = (cx + ddx3, cy + ddy3);
                    if self.gstate.path.len() < MAX_EPS_PATH_VERBS {
                        self.gstate
                            .path
                            .cubic_to(p1.0, p1.1, p2.0, p2.1, p3.0, p3.1);
                    }
                    self.gstate.current_point = Some(p3);
                }
            }
            "arc" => {
                if let Some([xc, yc, r, angle1, angle2]) = self.pop_n_nums::<5>() {
                    self.append_ps_arc(xc, yc, r, angle1, angle2, false);
                }
            }
            "arcn" => {
                if let Some([xc, yc, r, angle1, angle2]) = self.pop_n_nums::<5>() {
                    self.append_ps_arc(xc, yc, r, angle1, angle2, true);
                }
            }
            "closepath" => {
                if self.gstate.current_point.is_some()
                    && self.gstate.path.len() < MAX_EPS_PATH_VERBS
                {
                    self.gstate.path.close();
                    self.gstate.current_point = self.gstate.subpath_start;
                }
            }
            "rectfill" => {
                if let Some([x, y, w, h]) = self.pop_n_nums::<4>() {
                    let rect_path = self.transformed_rect_path(x, y, w, h);
                    self.draws.push(RecordedDraw {
                        path: rect_path,
                        kind: DrawKind::Fill {
                            fill_rule: FillRule::NonZero,
                            color: self.gstate.color,
                        },
                        clips: self.gstate.clips.clone(),
                    });
                }
            }
            "rectstroke" => {
                if let Some([x, y, w, h]) = self.pop_n_nums::<4>() {
                    let rect_path = self.transformed_rect_path(x, y, w, h);
                    let style = self.current_stroke_style();
                    self.draws.push(RecordedDraw {
                        path: rect_path,
                        kind: DrawKind::Stroke {
                            style,
                            color: self.gstate.color,
                        },
                        clips: self.gstate.clips.clone(),
                    });
                }
            }

            // Painting & clipping
            "stroke" => {
                if !self.gstate.path.is_empty() {
                    let path = std::mem::take(&mut self.gstate.path);
                    let style = self.current_stroke_style();
                    self.draws.push(RecordedDraw {
                        path,
                        kind: DrawKind::Stroke {
                            style,
                            color: self.gstate.color,
                        },
                        clips: self.gstate.clips.clone(),
                    });
                }
                self.gstate.current_point = None;
                self.gstate.subpath_start = None;
            }
            "fill" => {
                if !self.gstate.path.is_empty() {
                    let path = std::mem::take(&mut self.gstate.path);
                    self.draws.push(RecordedDraw {
                        path,
                        kind: DrawKind::Fill {
                            fill_rule: FillRule::NonZero,
                            color: self.gstate.color,
                        },
                        clips: self.gstate.clips.clone(),
                    });
                }
                self.gstate.current_point = None;
                self.gstate.subpath_start = None;
            }
            "eofill" => {
                if !self.gstate.path.is_empty() {
                    let path = std::mem::take(&mut self.gstate.path);
                    self.draws.push(RecordedDraw {
                        path,
                        kind: DrawKind::Fill {
                            fill_rule: FillRule::EvenOdd,
                            color: self.gstate.color,
                        },
                        clips: self.gstate.clips.clone(),
                    });
                }
                self.gstate.current_point = None;
                self.gstate.subpath_start = None;
            }
            "clip" => {
                if !self.gstate.path.is_empty() && self.gstate.clips.len() < 16 {
                    self.gstate
                        .clips
                        .push((self.gstate.path.clone(), FillRule::NonZero));
                }
            }
            "eoclip" => {
                if !self.gstate.path.is_empty() && self.gstate.clips.len() < 16 {
                    self.gstate
                        .clips
                        .push((self.gstate.path.clone(), FillRule::EvenOdd));
                }
            }

            // Graphics state
            "gsave" => {
                if self.gstack.len() < MAX_GSTATE_DEPTH {
                    self.gstack.push(self.gstate.clone());
                }
            }
            "grestore" => {
                if let Some(prev) = self.gstack.pop() {
                    self.gstate = prev;
                }
            }
            "setlinewidth" => {
                if let Some(w) = self.pop_num() {
                    self.gstate.line_width = w.abs();
                }
            }
            "setlinecap" => {
                if let Some(c) = self.pop_num() {
                    self.gstate.line_cap = match c.round() as i32 {
                        1 => LineCap::Round,
                        2 => LineCap::Square,
                        _ => LineCap::Butt,
                    };
                }
            }
            "setlinejoin" => {
                if let Some(j) = self.pop_num() {
                    self.gstate.line_join = match j.round() as i32 {
                        1 => LineJoin::Round,
                        2 => LineJoin::Bevel,
                        _ => LineJoin::Miter,
                    };
                }
            }
            "setmiterlimit" => {
                if let Some(m) = self.pop_num() {
                    self.gstate.miter_limit = m.max(1.0);
                }
            }
            "setdash" => {
                let offset = self.pop_num();
                let arr = self.stack.pop();
                if let (Some(off), Some(PsValue::Array(vals))) = (offset, arr) {
                    let dashes: Vec<f64> = vals
                        .iter()
                        .filter_map(PsValue::as_f64)
                        .filter(|d| *d >= 0.0)
                        .collect();
                    self.gstate.dash_array = dashes;
                    self.gstate.dash_offset = off;
                }
            }

            // Coordinate transforms
            "translate" => {
                if let Some([tx, ty]) = self.pop_n_nums::<2>() {
                    self.gstate.ctm = self.gstate.ctm.compose(&Transform2D::translate(tx, ty));
                }
            }
            "scale" => {
                if let Some([sx, sy]) = self.pop_n_nums::<2>() {
                    self.gstate.ctm = self.gstate.ctm.compose(&Transform2D::scale(sx, sy));
                }
            }
            "rotate" => {
                if let Some(deg) = self.pop_num() {
                    self.gstate.ctm = self.gstate.ctm.compose(&Transform2D::rotate_deg(deg));
                }
            }
            "concat" => {
                if let Some(PsValue::Array(vals)) = self.stack.pop()
                    && vals.len() == 6
                {
                    let mut m = [0.0f64; 6];
                    if vals.iter().enumerate().all(|(i, v)| {
                        v.as_f64().is_some_and(|n| {
                            m[i] = n;
                            true
                        })
                    }) {
                        let mat = Transform2D::from_array(m);
                        if mat.is_finite() {
                            self.gstate.ctm = self.gstate.ctm.compose(&mat);
                        }
                    }
                }
            }

            // Color operators
            "setrgbcolor" => {
                if let Some([r, g, b]) = self.pop_n_nums::<3>() {
                    self.gstate.color =
                        PaintColor::rgb(unit_to_u8(r), unit_to_u8(g), unit_to_u8(b));
                }
            }
            "setgray" => {
                if let Some(g) = self.pop_num() {
                    let c = unit_to_u8(g);
                    self.gstate.color = PaintColor::rgb(c, c, c);
                }
            }
            "setcmykcolor" => {
                if let Some([c, m, y, k]) = self.pop_n_nums::<4>() {
                    let c = c.clamp(0.0, 1.0);
                    let m = m.clamp(0.0, 1.0);
                    let y = y.clamp(0.0, 1.0);
                    let k = k.clamp(0.0, 1.0);
                    let r = (1.0 - c) * (1.0 - k);
                    let g = (1.0 - m) * (1.0 - k);
                    let b = (1.0 - y) * (1.0 - k);
                    self.gstate.color =
                        PaintColor::rgb(unit_to_u8(r), unit_to_u8(g), unit_to_u8(b));
                }
            }

            // Basic stack, arithmetic, and dictionary operators
            "pop" => {
                let _ = self.stack.pop();
            }
            "dup" => {
                if let Some(v) = self.stack.last().cloned() {
                    self.push(v);
                }
            }
            "exch" => {
                let len = self.stack.len();
                if len >= 2 {
                    self.stack.swap(len - 1, len - 2);
                }
            }
            "clear" => {
                self.stack.clear();
            }
            "neg" => {
                if let Some(x) = self.pop_num() {
                    self.push(PsValue::Number(-x));
                }
            }
            "add" => {
                if let Some([a, b]) = self.pop_n_nums::<2>() {
                    self.push(PsValue::Number(a + b));
                }
            }
            "sub" => {
                if let Some([a, b]) = self.pop_n_nums::<2>() {
                    self.push(PsValue::Number(a - b));
                }
            }
            "mul" => {
                if let Some([a, b]) = self.pop_n_nums::<2>() {
                    self.push(PsValue::Number(a * b));
                }
            }
            "div" => {
                if let Some([a, b]) = self.pop_n_nums::<2>()
                    && b.abs() > 1e-12
                {
                    self.push(PsValue::Number(a / b));
                }
            }
            "def" => {
                if let (Some(val), Some(PsValue::Name(key))) = (self.stack.pop(), self.stack.pop())
                    && self.dict.len() < 1024
                {
                    self.dict.insert(key, val);
                }
            }
            "bind" | "showpage" | "true" | "false" => {}
            _ => {}
        }

        Ok(())
    }

    fn append_ps_arc(
        &mut self,
        xc: f64,
        yc: f64,
        r: f64,
        angle1_deg: f64,
        angle2_deg: f64,
        clockwise: bool,
    ) {
        if !xc.is_finite()
            || !yc.is_finite()
            || !r.is_finite()
            || !angle1_deg.is_finite()
            || !angle2_deg.is_finite()
            || r < 0.0
        {
            return;
        }
        let a1 = angle1_deg * (PI / 180.0);
        let mut a2 = angle2_deg * (PI / 180.0);
        if clockwise {
            while a2 > a1 {
                a2 -= TAU;
            }
        } else {
            while a2 < a1 {
                a2 += TAU;
            }
        }
        let sweep = (a2 - a1).clamp(-TAU, TAU);

        let start_u = (xc + r * a1.cos(), yc + r * a1.sin());
        let start_d = self.gstate.ctm.transform_point(start_u.0, start_u.1);
        if self.gstate.path.len() < MAX_EPS_PATH_VERBS {
            if self.gstate.current_point.is_some() {
                self.gstate.path.line_to(start_d.0, start_d.1);
            } else {
                self.gstate.path.move_to(start_d.0, start_d.1);
                self.gstate.subpath_start = Some(start_d);
            }
        }
        self.gstate.current_point = Some(start_d);

        if sweep.abs() <= 1e-12 || r <= 1e-12 {
            return;
        }

        let segments = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
        let delta = sweep / (segments as f64);
        let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

        for i in 0..segments {
            if self.gstate.path.len() >= MAX_EPS_PATH_VERBS {
                break;
            }
            let eta0 = a1 + delta * (i as f64);
            let eta1 = eta0 + delta;
            let (s0, c0) = eta0.sin_cos();
            let (s1, c1) = eta1.sin_cos();

            let p0x = xc + r * c0;
            let p0y = yc + r * s0;
            let p3x = xc + r * c1;
            let p3y = yc + r * s1;

            let c1x = p0x - alpha * r * s0;
            let c1y = p0y + alpha * r * c0;
            let c2x = p3x + alpha * r * s1;
            let c2y = p3y - alpha * r * c1;

            let d1 = self.gstate.ctm.transform_point(c1x, c1y);
            let d2 = self.gstate.ctm.transform_point(c2x, c2y);
            let d3 = self.gstate.ctm.transform_point(p3x, p3y);
            self.gstate
                .path
                .cubic_to(d1.0, d1.1, d2.0, d2.1, d3.0, d3.1);
            self.gstate.current_point = Some(d3);
        }
    }

    fn transformed_rect_path(&self, x: f64, y: f64, w: f64, h: f64) -> VectorPath {
        let p0 = self.gstate.ctm.transform_point(x, y);
        let p1 = self.gstate.ctm.transform_point(x + w, y);
        let p2 = self.gstate.ctm.transform_point(x + w, y + h);
        let p3 = self.gstate.ctm.transform_point(x, y + h);
        let mut p = VectorPath::with_capacity(5);
        p.move_to(p0.0, p0.1)
            .line_to(p1.0, p1.1)
            .line_to(p2.0, p2.1)
            .line_to(p3.0, p3.1)
            .close();
        p
    }

    fn current_stroke_style(&self) -> StrokeStyle {
        let scale = ctm_avg_scale(&self.gstate.ctm);
        let width = if self.gstate.line_width == 0.0 {
            0.25
        } else {
            (self.gstate.line_width * scale).max(0.0)
        };
        let dash_array = self
            .gstate
            .dash_array
            .iter()
            .map(|d| (d * scale).max(0.0))
            .collect();
        StrokeStyle {
            width,
            dash_array,
            dash_offset: self.gstate.dash_offset * scale,
            cap: self.gstate.line_cap,
            join: self.gstate.line_join,
            miter_limit: self.gstate.miter_limit.max(1.0),
        }
    }

    fn computed_ps_bounds(&self) -> Option<EpsBoundingBox> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut found = false;
        for draw in &self.draws {
            if let Some(RectPx {
                x,
                y,
                width,
                height,
            }) = draw.path.bounding_box()
            {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + width);
                max_y = max_y.max(y + height);
                found = true;
            }
        }
        found.then_some(EpsBoundingBox {
            llx: min_x,
            lly: min_y,
            urx: max_x,
            ury: max_y,
        })
    }
}

#[inline]
fn dtransform(ctm: &Transform2D, dx: f64, dy: f64) -> (f64, f64) {
    (ctm.a * dx + ctm.c * dy, ctm.b * dx + ctm.d * dy)
}

#[inline]
fn ctm_avg_scale(ctm: &Transform2D) -> f64 {
    let sx = ctm.a.hypot(ctm.b);
    let sy = ctm.c.hypot(ctm.d);
    let avg = 0.5 * (sx + sy);
    if avg.is_finite() && avg > 1e-9 {
        avg
    } else {
        1.0
    }
}

#[inline]
fn unit_to_u8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}
