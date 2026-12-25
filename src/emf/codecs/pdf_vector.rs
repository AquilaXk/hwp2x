//! Direct PDF Content Stream Vector Graphics → Paint IR v2 Bridge (`pdf_vector`).
//!
//! Translates parsed PDF content stream operators (ISO 32000-1 §8–§9) — path construction
//! (`m`, `l`, `c`, `v`, `y`, `re`, `h`), painting (`S`, `s`, `f`, `F`, `f*`, `B`, `B*`,
//! `b`, `b*`, `n`), clipping (`W`, `W*`), graphics state (`q`, `Q`, `cm`, `w`, `J`, `j`,
//! `M`, `d`), colors (`g`/`G`, `rg`/`RG`, `k`/`K`), and text (`BT`/`ET`, `Tf`, `Tm`, `Td`,
//! `TD`, `T*`, `TL`, `Ts`, `Tc`, `Tw`, `Tz`, `Tr`, `Tj`, `TJ`, `'`, `"`) — directly into a
//! validated Paint IR v2 [`SceneLayerTree`] with Y-flip page transform.
//!
//! 100% safe Rust (zero `unsafe`, zero `std::time`) and WASM-compatible.

use crate::error::{Hwp2xError, Result};
use crate::paint::{
    BlendMode, ClipShape, FillRule, GroupMetadata, LayerNode, LineCap, LineJoin, PaintBrush,
    PaintColor, PaintCommand, PaintPlane, RotatedText, SceneLayerTree, SemanticRole, StrokeStyle,
    TextDecorations, Transform2D, VectorPath, validate_scene_tree,
};
use crate::pdf_import::parser::{PdfDocument, PdfLexer, PdfObj, PdfPageSpec};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Default maximum PDF content stream bytes accepted by [`parse_pdf_content_ops`].
pub const MAX_PDF_VECTOR_STREAM_BYTES: usize = 32 * 1024 * 1024;
/// Default maximum operators executed per page (DoS guard).
pub const MAX_PDF_VECTOR_OPS: usize = 250_000;
/// Maximum graphics state stack depth (`q`/`Q`).
pub const MAX_PDF_GSTATE_DEPTH: usize = 64;

/// Configuration options for [`pdf_ops_to_scene_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfVectorOptions {
    /// Target page index stored on the emitted [`SceneLayerTree`].
    pub page_index: usize,
    /// Coordinate scale from PDF points (`1/72 in`) to output pixels (`1.0` = pt, `96/72` = CSS px).
    pub scale: f64,
    /// Optional explicit PDF `/MediaBox [x0, y0, x1, y1]`; defaults to `[0, 0, width_pt, height_pt]`.
    pub media_box: Option<[f64; 4]>,
    /// Clockwise page rotation in degrees (`0`, `90`, `180`, `270`).
    pub rotate_deg: i32,
    /// Maximum number of operators processed before stopping gracefully.
    pub max_ops: usize,
    /// Maximum `q`/`Q` graphics state nesting depth.
    pub max_stack_depth: usize,
}

impl Default for PdfVectorOptions {
    fn default() -> Self {
        Self {
            page_index: 0,
            scale: 1.0,
            media_box: None,
            rotate_deg: 0,
            max_ops: MAX_PDF_VECTOR_OPS,
            max_stack_depth: MAX_PDF_GSTATE_DEPTH,
        }
    }
}

/// Element inside a PDF `TJ` adjusted text array.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum PdfTextAdjustment {
    Text(String),
    /// Horizontal adjustment in thousandths of a text-space unit (positive shifts left in PDF).
    Kern(f64),
}

/// Typed PDF content-stream vector, graphics-state, color, clip, and text operator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "camelCase")]
pub enum PdfVectorOp {
    // Graphics state & transforms
    Save,
    Restore,
    ConcatMatrix([f64; 6]),
    SetLineWidth(f64),
    SetLineCap(LineCap),
    SetLineJoin(LineJoin),
    SetMiterLimit(f64),
    SetDash {
        array: Vec<f64>,
        phase: f64,
    },
    SetFillAlpha(f64),
    SetStrokeAlpha(f64),
    SetBlendMode(BlendMode),

    // Color operators
    SetFillGray(f64),
    SetStrokeGray(f64),
    SetFillRgb(f64, f64, f64),
    SetStrokeRgb(f64, f64, f64),
    SetFillCmyk(f64, f64, f64, f64),
    SetStrokeCmyk(f64, f64, f64, f64),

    // Path construction
    MoveTo(f64, f64),
    LineTo(f64, f64),
    CurveTo(f64, f64, f64, f64, f64, f64),
    CurveToV(f64, f64, f64, f64),
    CurveToY(f64, f64, f64, f64),
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    ClosePath,

    // Clipping
    ClipNonZero,
    ClipEvenOdd,

    // Path painting
    Stroke,
    CloseAndStroke,
    FillNonZero,
    FillEvenOdd,
    FillAndStrokeNonZero,
    FillAndStrokeEvenOdd,
    CloseFillAndStrokeNonZero,
    CloseFillAndStrokeEvenOdd,
    EndPath,

    // Text state & emission
    BeginText,
    EndText,
    SetFont {
        name: String,
        size: f64,
    },
    SetTextMatrix([f64; 6]),
    MoveText(f64, f64),
    MoveTextSetLeading(f64, f64),
    NextLine,
    SetLeading(f64),
    SetTextRise(f64),
    SetCharSpacing(f64),
    SetWordSpacing(f64),
    SetHorizScale(f64),
    SetTextRenderMode(u8),
    ShowText(String),
    ShowTextAdjusted(Vec<PdfTextAdjustment>),
    NextLineShowText(String),
}

/// Compute the canonical PDF bottom-up to Paint IR v2 top-down Y-flip page transform.
///
/// Maps PDF user-space `(x, y)` inside `media_box = [x0, y0, x1, y1]` to top-down pixels
/// `(width_px, height_px)` accounting for `rotate_deg` (`0`, `90`, `180`, `270`) and `scale`.
pub fn page_y_flip_transform(
    media_box: [f64; 4],
    rotate_deg: i32,
    scale: f64,
) -> (Transform2D, f64, f64) {
    let [x0, y0, x1, y1] = media_box;
    let raw_w = (x1 - x0).abs().max(1.0);
    let raw_h = (y1 - y0).abs().max(1.0);
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let rot = rotate_deg.rem_euclid(360);

    // Normalize relative to (x0, y0) then apply rotation + Y-flip to top-down page coordinates.
    match rot {
        90 => {
            // x_top = (y - y0) * s, y_top = (x - x0) * s
            let xf = Transform2D {
                a: 0.0,
                b: s,
                c: s,
                d: 0.0,
                e: -y0 * s,
                f: -x0 * s,
            };
            (xf, raw_h * s, raw_w * s)
        }
        180 => {
            // x_top = (x1 - x) * s, y_top = (y - y0) * s
            let xf = Transform2D {
                a: -s,
                b: 0.0,
                c: 0.0,
                d: s,
                e: x1 * s,
                f: -y0 * s,
            };
            (xf, raw_w * s, raw_h * s)
        }
        270 => {
            // x_top = (y1 - y) * s, y_top = (x1 - x) * s
            let xf = Transform2D {
                a: 0.0,
                b: -s,
                c: -s,
                d: 0.0,
                e: y1 * s,
                f: x1 * s,
            };
            (xf, raw_h * s, raw_w * s)
        }
        _ => {
            // Standard upright Y-flip: x_top = (x - x0) * s, y_top = (y1 - y) * s
            let xf = Transform2D {
                a: s,
                b: 0.0,
                c: 0.0,
                d: -s,
                e: -x0 * s,
                f: y1 * s,
            };
            (xf, raw_w * s, raw_h * s)
        }
    }
}

/// Lex a raw PDF content stream into typed [`PdfVectorOp`] operators using `pdf_import::parser::PdfLexer`.
pub fn parse_pdf_content_ops(stream: &[u8]) -> Result<Vec<PdfVectorOp>> {
    if stream.len() > MAX_PDF_VECTOR_STREAM_BYTES {
        return Err(Hwp2xError::InvalidFormat(format!(
            "PDF content stream exceeds maximum size of {MAX_PDF_VECTOR_STREAM_BYTES} bytes"
        )));
    }
    let mut lex = PdfLexer::new(stream, MAX_PDF_VECTOR_STREAM_BYTES);
    let mut operands: Vec<PdfObj> = Vec::with_capacity(16);
    let mut ops: Vec<PdfVectorOp> = Vec::new();

    while ops.len() < MAX_PDF_VECTOR_OPS {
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
                let Some(kw) = lex.next_keyword() else {
                    if lex.pos() == pos_before {
                        break;
                    }
                    continue;
                };
                if let Some(op) = decode_pdf_keyword_op(&kw, &operands) {
                    ops.push(op);
                }
                operands.clear();
            }
            Err(_) => {
                operands.clear();
                break;
            }
        }
    }

    Ok(ops)
}

/// Bridge parsed [`PdfVectorOp`] operators directly into a validated Paint IR v2 [`SceneLayerTree`]
/// with the standard bottom-up → top-down Y-flip page transform.
pub fn pdf_ops_to_scene(
    ops: &[PdfVectorOp],
    page_width_pt: f64,
    page_height_pt: f64,
) -> Result<SceneLayerTree> {
    pdf_ops_to_scene_with_options(
        ops,
        page_width_pt,
        page_height_pt,
        &PdfVectorOptions::default(),
    )
}

/// Bridge parsed [`PdfVectorOp`] operators into a validated Paint IR v2 [`SceneLayerTree`]
/// with caller-specified [`PdfVectorOptions`].
pub fn pdf_ops_to_scene_with_options(
    ops: &[PdfVectorOp],
    page_width_pt: f64,
    page_height_pt: f64,
    opts: &PdfVectorOptions,
) -> Result<SceneLayerTree> {
    if !page_width_pt.is_finite()
        || !page_height_pt.is_finite()
        || page_width_pt <= 0.0
        || page_height_pt <= 0.0
    {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid PDF page dimensions: {page_width_pt} x {page_height_pt}"
        )));
    }

    let media_box = opts
        .media_box
        .unwrap_or([0.0, 0.0, page_width_pt, page_height_pt]);
    let (page_flip, width_px, height_px) =
        page_y_flip_transform(media_box, opts.rotate_deg, opts.scale);

    let mut bridge = PdfVectorBridge::new(page_flip, opts);
    bridge.execute_all(ops);
    let commands = bridge.finish();

    let mut tree = SceneLayerTree::new(opts.page_index, width_px, height_px);
    if !commands.is_empty() {
        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    id: Some(format!("pdf-page-{}", opts.page_index)),
                    label: Some("pdf-vector-content".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(commands)],
            },
        );
    }

    let report = validate_scene_tree(&tree, None);
    if !report.is_valid() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Generated PDF vector SceneLayerTree failed Paint IR validation ({} errors)",
            report.error_count()
        )));
    }
    Ok(tree)
}

/// Lex and bridge a raw PDF content stream directly into a validated Paint IR v2 [`SceneLayerTree`].
pub fn pdf_stream_to_scene(
    stream: &[u8],
    page_width_pt: f64,
    page_height_pt: f64,
) -> Result<SceneLayerTree> {
    let ops = parse_pdf_content_ops(stream)?;
    pdf_ops_to_scene(&ops, page_width_pt, page_height_pt)
}

/// Bridge an entire [`PdfPageSpec`] (from `pdf_import::parser`) into a validated Paint IR v2 [`SceneLayerTree`].
pub fn pdf_page_to_scene(doc: &PdfDocument, page: &PdfPageSpec) -> Result<SceneLayerTree> {
    let [x0, y0, x1, y1] = page.media_box;
    let w = (x1 - x0).abs().max(1.0);
    let h = (y1 - y0).abs().max(1.0);
    let mut combined = Vec::new();
    for (idx, stream) in page.content_streams.iter().enumerate() {
        if idx > 0 {
            combined.push(b'\n');
        }
        combined.extend_from_slice(stream);
    }
    let ops = parse_pdf_content_ops_with_resources(&combined, doc, &page.resources)?;
    let opts = PdfVectorOptions {
        page_index: page.page_index,
        media_box: Some(page.media_box),
        rotate_deg: page.rotate,
        ..PdfVectorOptions::default()
    };
    pdf_ops_to_scene_with_options(&ops, w, h, &opts)
}

fn parse_pdf_content_ops_with_resources(
    stream: &[u8],
    doc: &PdfDocument,
    resources: &std::collections::BTreeMap<String, PdfObj>,
) -> Result<Vec<PdfVectorOp>> {
    if stream.len() > MAX_PDF_VECTOR_STREAM_BYTES {
        return Err(Hwp2xError::InvalidFormat(format!(
            "PDF content stream exceeds maximum size of {MAX_PDF_VECTOR_STREAM_BYTES} bytes"
        )));
    }
    let extgstates = resources
        .get("ExtGState")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict);

    let mut lex = PdfLexer::new(stream, MAX_PDF_VECTOR_STREAM_BYTES);
    let mut operands: Vec<PdfObj> = Vec::with_capacity(16);
    let mut ops: Vec<PdfVectorOp> = Vec::new();

    while ops.len() < MAX_PDF_VECTOR_OPS {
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
                let Some(kw) = lex.next_keyword() else {
                    if lex.pos() == pos_before {
                        break;
                    }
                    continue;
                };
                if kw == "gs" {
                    if let Some(name) = operands.first().and_then(PdfObj::as_name)
                        && let Some(gs_map) = extgstates
                        && let Some(gs_ref) = gs_map.get(name)
                        && let Some(gs_dict) = doc.resolve(gs_ref).and_then(PdfObj::as_dict)
                    {
                        if let Some(lw) = gs_dict
                            .get("LW")
                            .and_then(|v| doc.resolve(v))
                            .and_then(PdfObj::as_f64)
                        {
                            ops.push(PdfVectorOp::SetLineWidth(lw.abs()));
                        }
                        if let Some(ca) = gs_dict
                            .get("ca")
                            .and_then(|v| doc.resolve(v))
                            .and_then(PdfObj::as_f64)
                        {
                            ops.push(PdfVectorOp::SetFillAlpha(ca.clamp(0.0, 1.0)));
                        }
                        if let Some(ca_s) = gs_dict
                            .get("CA")
                            .and_then(|v| doc.resolve(v))
                            .and_then(PdfObj::as_f64)
                        {
                            ops.push(PdfVectorOp::SetStrokeAlpha(ca_s.clamp(0.0, 1.0)));
                        }
                        if let Some(bm) = gs_dict
                            .get("BM")
                            .and_then(|v| doc.resolve(v))
                            .and_then(PdfObj::as_name)
                        {
                            ops.push(PdfVectorOp::SetBlendMode(parse_pdf_blend_mode(bm)));
                        }
                    }
                } else if let Some(op) = decode_pdf_keyword_op(&kw, &operands) {
                    ops.push(op);
                }
                operands.clear();
            }
            Err(_) => {
                operands.clear();
                break;
            }
        }
    }

    Ok(ops)
}

// ============================================================================
// Internal PDF Content-Stream Decoder & State Machine
// ============================================================================

fn arg_f64(args: &[PdfObj], idx: usize) -> Option<f64> {
    args.get(idx)
        .and_then(PdfObj::as_f64)
        .filter(|v| v.is_finite())
}

fn decode_pdf_bytes_lossy(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    // Fall back to WinAnsi/Latin-1 byte mapping for legacy PDF text strings.
    bytes.iter().map(|&b| char::from(b)).collect()
}

fn parse_pdf_blend_mode(name: &str) -> BlendMode {
    match name {
        "Multiply" => BlendMode::Multiply,
        "Screen" => BlendMode::Screen,
        "Overlay" => BlendMode::Overlay,
        "Darken" => BlendMode::Darken,
        "Lighten" => BlendMode::Lighten,
        "ColorDodge" => BlendMode::ColorDodge,
        "ColorBurn" => BlendMode::ColorBurn,
        "HardLight" => BlendMode::HardLight,
        "SoftLight" => BlendMode::SoftLight,
        "Difference" => BlendMode::Difference,
        "Exclusion" => BlendMode::Exclusion,
        _ => BlendMode::Normal,
    }
}

fn decode_pdf_keyword_op(kw: &str, args: &[PdfObj]) -> Option<PdfVectorOp> {
    match kw {
        "q" => Some(PdfVectorOp::Save),
        "Q" => Some(PdfVectorOp::Restore),
        "cm" => Some(PdfVectorOp::ConcatMatrix([
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
            arg_f64(args, 3)?,
            arg_f64(args, 4)?,
            arg_f64(args, 5)?,
        ])),
        "w" => Some(PdfVectorOp::SetLineWidth(arg_f64(args, 0)?.abs())),
        "J" => {
            let cap = match arg_f64(args, 0)?.round() as i64 {
                1 => LineCap::Round,
                2 => LineCap::Square,
                _ => LineCap::Butt,
            };
            Some(PdfVectorOp::SetLineCap(cap))
        }
        "j" => {
            let join = match arg_f64(args, 0)?.round() as i64 {
                1 => LineJoin::Round,
                2 => LineJoin::Bevel,
                _ => LineJoin::Miter,
            };
            Some(PdfVectorOp::SetLineJoin(join))
        }
        "M" => Some(PdfVectorOp::SetMiterLimit(arg_f64(args, 0)?.max(1.0))),
        "d" => {
            let arr = args.first()?.as_array()?;
            let phase = arg_f64(args, 1).unwrap_or(0.0);
            let dashes: Vec<f64> = arr
                .iter()
                .filter_map(PdfObj::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .collect();
            Some(PdfVectorOp::SetDash {
                array: dashes,
                phase,
            })
        }
        "g" => Some(PdfVectorOp::SetFillGray(arg_f64(args, 0)?)),
        "G" => Some(PdfVectorOp::SetStrokeGray(arg_f64(args, 0)?)),
        "rg" => Some(PdfVectorOp::SetFillRgb(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
        )),
        "RG" => Some(PdfVectorOp::SetStrokeRgb(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
        )),
        "k" => Some(PdfVectorOp::SetFillCmyk(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
            arg_f64(args, 3)?,
        )),
        "K" => Some(PdfVectorOp::SetStrokeCmyk(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
            arg_f64(args, 3)?,
        )),
        "sc" | "scn" => {
            let nums: Vec<f64> = args
                .iter()
                .filter_map(PdfObj::as_f64)
                .filter(|v| v.is_finite())
                .collect();
            match nums.len() {
                1 => Some(PdfVectorOp::SetFillGray(nums[0])),
                3 => Some(PdfVectorOp::SetFillRgb(nums[0], nums[1], nums[2])),
                4 => Some(PdfVectorOp::SetFillCmyk(nums[0], nums[1], nums[2], nums[3])),
                _ => None,
            }
        }
        "SC" | "SCN" => {
            let nums: Vec<f64> = args
                .iter()
                .filter_map(PdfObj::as_f64)
                .filter(|v| v.is_finite())
                .collect();
            match nums.len() {
                1 => Some(PdfVectorOp::SetStrokeGray(nums[0])),
                3 => Some(PdfVectorOp::SetStrokeRgb(nums[0], nums[1], nums[2])),
                4 => Some(PdfVectorOp::SetStrokeCmyk(
                    nums[0], nums[1], nums[2], nums[3],
                )),
                _ => None,
            }
        }
        "m" => Some(PdfVectorOp::MoveTo(arg_f64(args, 0)?, arg_f64(args, 1)?)),
        "l" => Some(PdfVectorOp::LineTo(arg_f64(args, 0)?, arg_f64(args, 1)?)),
        "c" => Some(PdfVectorOp::CurveTo(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
            arg_f64(args, 3)?,
            arg_f64(args, 4)?,
            arg_f64(args, 5)?,
        )),
        "v" => Some(PdfVectorOp::CurveToV(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
            arg_f64(args, 3)?,
        )),
        "y" => Some(PdfVectorOp::CurveToY(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
            arg_f64(args, 3)?,
        )),
        "re" => Some(PdfVectorOp::Rect {
            x: arg_f64(args, 0)?,
            y: arg_f64(args, 1)?,
            width: arg_f64(args, 2)?,
            height: arg_f64(args, 3)?,
        }),
        "h" => Some(PdfVectorOp::ClosePath),
        "W" => Some(PdfVectorOp::ClipNonZero),
        "W*" => Some(PdfVectorOp::ClipEvenOdd),
        "S" => Some(PdfVectorOp::Stroke),
        "s" => Some(PdfVectorOp::CloseAndStroke),
        "f" | "F" => Some(PdfVectorOp::FillNonZero),
        "f*" => Some(PdfVectorOp::FillEvenOdd),
        "B" => Some(PdfVectorOp::FillAndStrokeNonZero),
        "B*" => Some(PdfVectorOp::FillAndStrokeEvenOdd),
        "b" => Some(PdfVectorOp::CloseFillAndStrokeNonZero),
        "b*" => Some(PdfVectorOp::CloseFillAndStrokeEvenOdd),
        "n" => Some(PdfVectorOp::EndPath),
        "BT" => Some(PdfVectorOp::BeginText),
        "ET" => Some(PdfVectorOp::EndText),
        "Tf" => Some(PdfVectorOp::SetFont {
            name: args.first()?.as_name()?.to_string(),
            size: arg_f64(args, 1)?.abs(),
        }),
        "Tm" => Some(PdfVectorOp::SetTextMatrix([
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
            arg_f64(args, 2)?,
            arg_f64(args, 3)?,
            arg_f64(args, 4)?,
            arg_f64(args, 5)?,
        ])),
        "Td" => Some(PdfVectorOp::MoveText(arg_f64(args, 0)?, arg_f64(args, 1)?)),
        "TD" => Some(PdfVectorOp::MoveTextSetLeading(
            arg_f64(args, 0)?,
            arg_f64(args, 1)?,
        )),
        "T*" => Some(PdfVectorOp::NextLine),
        "TL" => Some(PdfVectorOp::SetLeading(arg_f64(args, 0)?)),
        "Ts" => Some(PdfVectorOp::SetTextRise(arg_f64(args, 0)?)),
        "Tc" => Some(PdfVectorOp::SetCharSpacing(arg_f64(args, 0)?)),
        "Tw" => Some(PdfVectorOp::SetWordSpacing(arg_f64(args, 0)?)),
        "Tz" => Some(PdfVectorOp::SetHorizScale(arg_f64(args, 0)?)),
        "Tr" => Some(PdfVectorOp::SetTextRenderMode(
            (arg_f64(args, 0)?.round() as i64).clamp(0, 7) as u8,
        )),
        "Tj" => Some(PdfVectorOp::ShowText(decode_pdf_bytes_lossy(
            args.first()?.as_bytes()?,
        ))),
        "'" => Some(PdfVectorOp::NextLineShowText(decode_pdf_bytes_lossy(
            args.first()?.as_bytes()?,
        ))),
        "\"" => Some(PdfVectorOp::NextLineShowText(decode_pdf_bytes_lossy(
            args.get(2)?.as_bytes()?,
        ))),
        "TJ" => {
            let arr = args.first()?.as_array()?;
            let mut items = Vec::with_capacity(arr.len());
            for elem in arr {
                if let Some(raw) = elem.as_bytes() {
                    items.push(PdfTextAdjustment::Text(decode_pdf_bytes_lossy(raw)));
                } else if let Some(k) = elem.as_f64()
                    && k.is_finite()
                {
                    items.push(PdfTextAdjustment::Kern(k));
                }
            }
            Some(PdfVectorOp::ShowTextAdjusted(items))
        }
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct PdfGraphicsState {
    ctm: Transform2D,
    fill_color: PaintColor,
    stroke_color: PaintColor,
    fill_alpha: f64,
    stroke_alpha: f64,
    blend_mode: BlendMode,
    line_width: f64,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f64,
    dash_array: Vec<f64>,
    dash_phase: f64,
    font_name: String,
    font_size: f64,
    leading: f64,
    rise: f64,
    char_spacing: f64,
    word_spacing: f64,
    horiz_scale: f64,
    rendering_mode: u8,
    /// Number of `PushClip` commands emitted within this graphics-state frame.
    clips_in_frame: usize,
}

impl Default for PdfGraphicsState {
    fn default() -> Self {
        Self {
            ctm: Transform2D::identity(),
            fill_color: PaintColor::BLACK,
            stroke_color: PaintColor::BLACK,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            blend_mode: BlendMode::Normal,
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            dash_array: Vec::new(),
            dash_phase: 0.0,
            font_name: "sans-serif".to_string(),
            font_size: 12.0,
            leading: 0.0,
            rise: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horiz_scale: 100.0,
            rendering_mode: 0,
            clips_in_frame: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PendingPathItem {
    MoveTo(f64, f64),
    LineTo(f64, f64),
    CubicTo(f64, f64, f64, f64, f64, f64),
    Rect(f64, f64, f64, f64),
    Close,
}

struct PdfVectorBridge {
    page_flip: Transform2D,
    max_ops: usize,
    max_stack_depth: usize,
    state: PdfGraphicsState,
    stack: Vec<PdfGraphicsState>,
    path: Vec<PendingPathItem>,
    cur_pt: (f64, f64),
    start_pt: (f64, f64),
    pending_clip: Option<FillRule>,
    in_text: bool,
    tm: Transform2D,
    tlm: Transform2D,
    commands: Vec<PaintCommand>,
    active_clips_total: usize,
}

impl PdfVectorBridge {
    fn new(page_flip: Transform2D, opts: &PdfVectorOptions) -> Self {
        Self {
            page_flip,
            max_ops: opts.max_ops,
            max_stack_depth: opts.max_stack_depth.min(MAX_PDF_GSTATE_DEPTH),
            state: PdfGraphicsState::default(),
            stack: Vec::new(),
            path: Vec::new(),
            cur_pt: (0.0, 0.0),
            start_pt: (0.0, 0.0),
            pending_clip: None,
            in_text: false,
            tm: Transform2D::identity(),
            tlm: Transform2D::identity(),
            commands: Vec::new(),
            active_clips_total: 0,
        }
    }

    fn execute_all(&mut self, ops: &[PdfVectorOp]) {
        for op in ops.iter().take(self.max_ops) {
            self.execute_op(op);
        }
    }

    fn finish(mut self) -> Vec<PaintCommand> {
        // Ensure every pushed clip is closed cleanly for Paint IR structural validity.
        while self.active_clips_total > 0 {
            self.commands.push(PaintCommand::PopClip);
            self.active_clips_total -= 1;
        }
        self.commands
    }

    fn total_transform(&self) -> Transform2D {
        self.page_flip.compose(&self.state.ctm)
    }

    fn execute_op(&mut self, op: &PdfVectorOp) {
        match op {
            PdfVectorOp::Save => {
                if self.stack.len() < self.max_stack_depth {
                    self.stack.push(self.state.clone());
                    self.state.clips_in_frame = 0;
                }
            }
            PdfVectorOp::Restore => {
                // Pop any clips pushed since matching `Save`.
                while self.state.clips_in_frame > 0 && self.active_clips_total > 0 {
                    self.commands.push(PaintCommand::PopClip);
                    self.state.clips_in_frame -= 1;
                    self.active_clips_total -= 1;
                }
                if let Some(prev) = self.stack.pop() {
                    self.state = prev;
                }
            }
            PdfVectorOp::ConcatMatrix(m) => {
                let xf = Transform2D::from_array(*m);
                if xf.is_finite() {
                    self.state.ctm = self.state.ctm.compose(&xf);
                }
            }
            PdfVectorOp::SetLineWidth(w) => {
                if w.is_finite() {
                    self.state.line_width = w.abs();
                }
            }
            PdfVectorOp::SetLineCap(cap) => self.state.line_cap = *cap,
            PdfVectorOp::SetLineJoin(join) => self.state.line_join = *join,
            PdfVectorOp::SetMiterLimit(m) => {
                if m.is_finite() {
                    self.state.miter_limit = m.max(1.0);
                }
            }
            PdfVectorOp::SetDash { array, phase } => {
                self.state.dash_array = array
                    .iter()
                    .copied()
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .collect();
                self.state.dash_phase = if phase.is_finite() { *phase } else { 0.0 };
            }
            PdfVectorOp::SetFillAlpha(a) => {
                if a.is_finite() {
                    self.state.fill_alpha = a.clamp(0.0, 1.0);
                }
            }
            PdfVectorOp::SetStrokeAlpha(a) => {
                if a.is_finite() {
                    self.state.stroke_alpha = a.clamp(0.0, 1.0);
                }
            }
            PdfVectorOp::SetBlendMode(bm) => self.state.blend_mode = *bm,

            PdfVectorOp::SetFillGray(g) => {
                self.state.fill_color = color_from_gray(*g);
            }
            PdfVectorOp::SetStrokeGray(g) => {
                self.state.stroke_color = color_from_gray(*g);
            }
            PdfVectorOp::SetFillRgb(r, g, b) => {
                self.state.fill_color = color_from_rgb(*r, *g, *b);
            }
            PdfVectorOp::SetStrokeRgb(r, g, b) => {
                self.state.stroke_color = color_from_rgb(*r, *g, *b);
            }
            PdfVectorOp::SetFillCmyk(c, m, y, k) => {
                self.state.fill_color = color_from_cmyk(*c, *m, *y, *k);
            }
            PdfVectorOp::SetStrokeCmyk(c, m, y, k) => {
                self.state.stroke_color = color_from_cmyk(*c, *m, *y, *k);
            }

            PdfVectorOp::MoveTo(x, y) => {
                if x.is_finite() && y.is_finite() {
                    self.path.push(PendingPathItem::MoveTo(*x, *y));
                    self.cur_pt = (*x, *y);
                    self.start_pt = (*x, *y);
                }
            }
            PdfVectorOp::LineTo(x, y) => {
                if x.is_finite() && y.is_finite() {
                    self.path.push(PendingPathItem::LineTo(*x, *y));
                    self.cur_pt = (*x, *y);
                }
            }
            PdfVectorOp::CurveTo(x1, y1, x2, y2, x3, y3) => {
                if x1.is_finite()
                    && y1.is_finite()
                    && x2.is_finite()
                    && y2.is_finite()
                    && x3.is_finite()
                    && y3.is_finite()
                {
                    self.path
                        .push(PendingPathItem::CubicTo(*x1, *y1, *x2, *y2, *x3, *y3));
                    self.cur_pt = (*x3, *y3);
                }
            }
            PdfVectorOp::CurveToV(x2, y2, x3, y3) => {
                if x2.is_finite() && y2.is_finite() && x3.is_finite() && y3.is_finite() {
                    let (x1, y1) = self.cur_pt;
                    self.path
                        .push(PendingPathItem::CubicTo(x1, y1, *x2, *y2, *x3, *y3));
                    self.cur_pt = (*x3, *y3);
                }
            }
            PdfVectorOp::CurveToY(x1, y1, x3, y3) => {
                if x1.is_finite() && y1.is_finite() && x3.is_finite() && y3.is_finite() {
                    self.path
                        .push(PendingPathItem::CubicTo(*x1, *y1, *x3, *y3, *x3, *y3));
                    self.cur_pt = (*x3, *y3);
                }
            }
            PdfVectorOp::Rect {
                x,
                y,
                width,
                height,
            } => {
                if x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite() {
                    self.path
                        .push(PendingPathItem::Rect(*x, *y, *width, *height));
                    self.cur_pt = (*x, *y);
                    self.start_pt = (*x, *y);
                }
            }
            PdfVectorOp::ClosePath => {
                self.path.push(PendingPathItem::Close);
                self.cur_pt = self.start_pt;
            }

            PdfVectorOp::ClipNonZero => self.pending_clip = Some(FillRule::NonZero),
            PdfVectorOp::ClipEvenOdd => self.pending_clip = Some(FillRule::EvenOdd),

            PdfVectorOp::Stroke => self.paint_path(None, true, false),
            PdfVectorOp::CloseAndStroke => self.paint_path(None, true, true),
            PdfVectorOp::FillNonZero => self.paint_path(Some(FillRule::NonZero), false, false),
            PdfVectorOp::FillEvenOdd => self.paint_path(Some(FillRule::EvenOdd), false, false),
            PdfVectorOp::FillAndStrokeNonZero => {
                self.paint_path(Some(FillRule::NonZero), true, false);
            }
            PdfVectorOp::FillAndStrokeEvenOdd => {
                self.paint_path(Some(FillRule::EvenOdd), true, false);
            }
            PdfVectorOp::CloseFillAndStrokeNonZero => {
                self.paint_path(Some(FillRule::NonZero), true, true);
            }
            PdfVectorOp::CloseFillAndStrokeEvenOdd => {
                self.paint_path(Some(FillRule::EvenOdd), true, true);
            }
            PdfVectorOp::EndPath => {
                self.apply_pending_clip();
                self.path.clear();
            }

            PdfVectorOp::BeginText => {
                self.in_text = true;
                self.tm = Transform2D::identity();
                self.tlm = Transform2D::identity();
            }
            PdfVectorOp::EndText => {
                self.in_text = false;
            }
            PdfVectorOp::SetFont { name, size } => {
                self.state.font_name = clean_pdf_font_name(name);
                if size.is_finite() {
                    self.state.font_size = size.abs();
                }
            }
            PdfVectorOp::SetTextMatrix(m) => {
                let xf = Transform2D::from_array(*m);
                if xf.is_finite() {
                    self.tm = xf;
                    self.tlm = xf;
                }
            }
            PdfVectorOp::MoveText(tx, ty) => {
                if tx.is_finite() && ty.is_finite() {
                    self.tlm = self.tlm.compose(&Transform2D::translate(*tx, *ty));
                    self.tm = self.tlm;
                }
            }
            PdfVectorOp::MoveTextSetLeading(tx, ty) => {
                if tx.is_finite() && ty.is_finite() {
                    self.state.leading = -*ty;
                    self.tlm = self.tlm.compose(&Transform2D::translate(*tx, *ty));
                    self.tm = self.tlm;
                }
            }
            PdfVectorOp::NextLine => {
                let dy = -self.state.leading;
                self.tlm = self.tlm.compose(&Transform2D::translate(0.0, dy));
                self.tm = self.tlm;
            }
            PdfVectorOp::SetLeading(l) => {
                if l.is_finite() {
                    self.state.leading = *l;
                }
            }
            PdfVectorOp::SetTextRise(r) => {
                if r.is_finite() {
                    self.state.rise = *r;
                }
            }
            PdfVectorOp::SetCharSpacing(c) => {
                if c.is_finite() {
                    self.state.char_spacing = *c;
                }
            }
            PdfVectorOp::SetWordSpacing(w) => {
                if w.is_finite() {
                    self.state.word_spacing = *w;
                }
            }
            PdfVectorOp::SetHorizScale(tz) => {
                if tz.is_finite() {
                    self.state.horiz_scale = tz.clamp(10.0, 1000.0);
                }
            }
            PdfVectorOp::SetTextRenderMode(tr) => {
                self.state.rendering_mode = (*tr).min(7);
            }
            PdfVectorOp::ShowText(s) => {
                self.emit_text_run(s);
            }
            PdfVectorOp::NextLineShowText(s) => {
                let dy = -self.state.leading;
                self.tlm = self.tlm.compose(&Transform2D::translate(0.0, dy));
                self.tm = self.tlm;
                self.emit_text_run(s);
            }
            PdfVectorOp::ShowTextAdjusted(items) => {
                let mut buf = String::new();
                for item in items {
                    match item {
                        PdfTextAdjustment::Text(s) => buf.push_str(s),
                        PdfTextAdjustment::Kern(k) => {
                            // Large negative kerning corresponds to a word space in PDF TJ arrays.
                            if *k <= -180.0 {
                                buf.push(' ');
                            } else if k.abs() > 600.0 {
                                if !buf.is_empty() {
                                    self.emit_text_run(&buf);
                                    buf.clear();
                                }
                                let shift = -(*k / 1000.0)
                                    * self.state.font_size
                                    * (self.state.horiz_scale / 100.0);
                                self.tm = self.tm.compose(&Transform2D::translate(shift, 0.0));
                            }
                        }
                    }
                }
                if !buf.is_empty() {
                    self.emit_text_run(&buf);
                }
            }
        }
    }

    fn build_transformed_path(&self, close_before_paint: bool) -> VectorPath {
        let xf = self.total_transform();
        let mut vp = VectorPath::with_capacity(self.path.len() + usize::from(close_before_paint));
        for &item in &self.path {
            match item {
                PendingPathItem::MoveTo(x, y) => {
                    let (nx, ny) = xf.transform_point(x, y);
                    vp.move_to(nx, ny);
                }
                PendingPathItem::LineTo(x, y) => {
                    let (nx, ny) = xf.transform_point(x, y);
                    vp.line_to(nx, ny);
                }
                PendingPathItem::CubicTo(x1, y1, x2, y2, x3, y3) => {
                    let (nx1, ny1) = xf.transform_point(x1, y1);
                    let (nx2, ny2) = xf.transform_point(x2, y2);
                    let (nx3, ny3) = xf.transform_point(x3, y3);
                    vp.cubic_to(nx1, ny1, nx2, ny2, nx3, ny3);
                }
                PendingPathItem::Rect(x, y, w, h) => {
                    let (p0x, p0y) = xf.transform_point(x, y);
                    let (p1x, p1y) = xf.transform_point(x + w, y);
                    let (p2x, p2y) = xf.transform_point(x + w, y + h);
                    let (p3x, p3y) = xf.transform_point(x, y + h);
                    vp.move_to(p0x, p0y)
                        .line_to(p1x, p1y)
                        .line_to(p2x, p2y)
                        .line_to(p3x, p3y)
                        .close();
                }
                PendingPathItem::Close => {
                    vp.close();
                }
            }
        }
        if close_before_paint && !vp.is_empty() {
            vp.close();
        }
        vp
    }

    fn apply_pending_clip(&mut self) {
        let Some(fill_rule) = self.pending_clip.take() else {
            return;
        };
        if self.path.is_empty() {
            return;
        }
        let xf = self.total_transform();
        let shape = if self.path.len() == 1
            && let PendingPathItem::Rect(x, y, w, h) = self.path[0]
            && xf.b.abs() <= 1e-9
            && xf.c.abs() <= 1e-9
        {
            let (p0x, p0y) = xf.transform_point(x, y);
            let (p1x, p1y) = xf.transform_point(x + w, y + h);
            let min_x = p0x.min(p1x);
            let min_y = p0y.min(p1y);
            ClipShape::Rect(RectPx {
                x: min_x,
                y: min_y,
                width: (p0x - p1x).abs(),
                height: (p0y - p1y).abs(),
            })
        } else {
            let vp = self.build_transformed_path(false);
            if vp.is_empty() || !vp.is_finite() {
                return;
            }
            ClipShape::VectorPath {
                path: vp,
                fill_rule,
            }
        };

        if shape.is_finite() {
            self.commands.push(PaintCommand::PushClip { shape });
            self.state.clips_in_frame += 1;
            self.active_clips_total += 1;
        }
    }

    fn paint_path(&mut self, fill_rule: Option<FillRule>, do_stroke: bool, close: bool) {
        // Per ISO 32000-1 §8.5.4, a pending W/W* clip takes effect on the path-painting operator.
        // We paint first with the path, then apply the clip to subsequent drawings.
        if !self.path.is_empty() {
            let vp = self.build_transformed_path(close);
            if !vp.is_empty() && vp.is_finite() {
                let needs_blend = self.state.blend_mode != BlendMode::Normal;
                if needs_blend {
                    self.commands.push(PaintCommand::PushOpacity {
                        opacity: 1.0,
                        blend_mode: self.state.blend_mode,
                        isolated: false,
                    });
                }

                if let Some(rule) = fill_rule {
                    let fill_col = self
                        .state
                        .fill_color
                        .with_alpha(alpha_to_u8(self.state.fill_alpha));
                    if fill_col.a > 0 {
                        self.commands.push(PaintCommand::FillPath {
                            path: vp.clone(),
                            fill_rule: rule,
                            brush: PaintBrush::Solid(fill_col),
                        });
                    }
                }

                if do_stroke {
                    let stroke_col = self
                        .state
                        .stroke_color
                        .with_alpha(alpha_to_u8(self.state.stroke_alpha));
                    if stroke_col.a > 0 {
                        let scale = self.total_transform().determinant().abs().sqrt().max(1e-4);
                        let eff_w = (self.state.line_width * scale).max(0.25);
                        let dash_array = self
                            .state
                            .dash_array
                            .iter()
                            .map(|&d| (d * scale).max(0.0))
                            .collect();
                        let stroke = StrokeStyle {
                            width: eff_w,
                            dash_array,
                            dash_offset: self.state.dash_phase * scale,
                            cap: self.state.line_cap,
                            join: self.state.line_join,
                            miter_limit: self.state.miter_limit.max(1.0),
                        };
                        self.commands.push(PaintCommand::StrokePath {
                            path: vp,
                            stroke,
                            color: stroke_col,
                        });
                    }
                }

                if needs_blend {
                    self.commands.push(PaintCommand::PopOpacity);
                }
            }
        }

        self.apply_pending_clip();
        self.path.clear();
    }

    fn emit_text_run(&mut self, text: &str) {
        if !self.in_text || text.is_empty() {
            return;
        }
        let hscale = (self.state.horiz_scale / 100.0).max(0.1);
        let char_count = text.chars().count() as f64;
        let spaces = text.chars().filter(|&c| c == ' ').count() as f64;
        let advance_text = (char_count * self.state.font_size * 0.55
            + char_count * self.state.char_spacing
            + spaces * self.state.word_spacing)
            * hscale;

        if self.state.rendering_mode != 3 {
            let trm = self.state.ctm.compose(&self.tm);
            let (px, py) = trm.transform_point(0.0, self.state.rise);
            let (sx, sy) = self.page_flip.transform_point(px, py);

            let screen_trm = self.page_flip.compose(&trm);
            let scale_y = screen_trm
                .c
                .hypot(screen_trm.d)
                .max(screen_trm.a.hypot(screen_trm.b))
                .max(0.01);
            let scale_x = screen_trm.a.hypot(screen_trm.b).max(0.01);
            let font_size_px = (self.state.font_size * scale_y).clamp(1.0, 512.0);
            let width_px = (advance_text.abs() * scale_x).max(1.0);
            let rot_deg = screen_trm.b.atan2(screen_trm.a).to_degrees();

            if sx.is_finite() && sy.is_finite() {
                let mut decorations = TextDecorations::default();
                if rot_deg.abs() > 1e-3 && rot_deg.is_finite() {
                    decorations.rotated = Some(RotatedText {
                        angle_deg: rot_deg,
                        pivot_x: sx,
                        pivot_y: sy,
                    });
                }
                let color = self
                    .state
                    .fill_color
                    .with_alpha(alpha_to_u8(self.state.fill_alpha));
                self.commands.push(PaintCommand::DrawText {
                    x: sx,
                    y: sy,
                    text: text.to_string(),
                    font_family: self.state.font_name.clone(),
                    font_resource_id: None,
                    font_size_px,
                    bold: self.state.font_name.to_ascii_lowercase().contains("bold"),
                    italic: self.state.font_name.to_ascii_lowercase().contains("italic")
                        || self
                            .state
                            .font_name
                            .to_ascii_lowercase()
                            .contains("oblique"),
                    color,
                    width_px,
                    ratio_percent: (self.state.horiz_scale.round() as u16).clamp(10, 1000),
                    spacing_percent: 0,
                    decorations: Box::new(decorations),
                    source_id: None,
                    editor_only: false,
                });
            }
        }

        self.tm = self.tm.compose(&Transform2D::translate(advance_text, 0.0));
    }
}

#[inline]
fn alpha_to_u8(a: f64) -> u8 {
    (a.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
fn channel_to_u8(v: f64) -> u8 {
    let clamped = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    (clamped * 255.0).round() as u8
}

fn color_from_gray(g: f64) -> PaintColor {
    let u = channel_to_u8(g);
    PaintColor::rgb(u, u, u)
}

fn color_from_rgb(r: f64, g: f64, b: f64) -> PaintColor {
    PaintColor::rgb(channel_to_u8(r), channel_to_u8(g), channel_to_u8(b))
}

fn color_from_cmyk(c: f64, m: f64, y: f64, k: f64) -> PaintColor {
    let cc = if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mm = if m.is_finite() {
        m.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let yy = if y.is_finite() {
        y.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let kk = if k.is_finite() {
        k.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let r = (1.0 - cc) * (1.0 - kk);
    let g = (1.0 - mm) * (1.0 - kk);
    let b = (1.0 - yy) * (1.0 - kk);
    color_from_rgb(r, g, b)
}

fn clean_pdf_font_name(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('/');
    // Strip 6-letter subset tag prefix like `ABCDEF+Helvetica` -> `Helvetica`.
    if let Some((prefix, rest)) = trimmed.split_once('+')
        && prefix.len() == 6
        && prefix.bytes().all(|b| b.is_ascii_uppercase())
        && !rest.is_empty()
    {
        return rest.to_string();
    }
    if trimmed.is_empty() {
        "sans-serif".to_string()
    } else {
        trimmed.to_string()
    }
}
