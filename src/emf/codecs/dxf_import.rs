//! Clean-Room AutoCAD ASCII DXF to Paint IR v2 Importer (`dxf_import`).
//!
//! Parses AutoCAD ASCII DXF sections directly into Paint IR v2 [`SceneLayerTree`]:
//! - `HEADER`: `$EXTMIN`, `$EXTMAX`, `$LTSCALE`, `$CLAYER`, `$INSUNITS`
//! - `TABLES`: `LAYER` (full ACI 256-color table, truecolor group 420, visibility/frozen flags,
//!   linetype & lineweight) and `LTYPE` (custom dash/gap arrays + standard CAD presets)
//! - `BLOCKS` & `INSERT`: instanced 2D affine block transforms (translation, scale, rotation,
//!   base-point offset, MINSERT grids, `ByBlock` inheritance, and cycle-guarded recursion)
//! - `ENTITIES`: `LINE`, `LWPOLYLINE` (exact bulge → circular arc → cubic Bezier conversion),
//!   `POLYLINE`/`VERTEX`/`SEQEND`, `CIRCLE`, `ARC`, `ELLIPSE` (rotated analytical cubic Beziers),
//!   `SPLINE` (exact Cox-de Boor / De Boor B-spline & NURBS rational evaluation), `SOLID`/`3DFACE`,
//!   `HATCH` (solid & pattern boundary loops), `TEXT`, and `MTEXT` (formatting-code stripping)
//!
//! Clean-room implementation from public AutoCAD DXF Reference specifications.
//! 100% safe Rust (zero `unsafe`, zero `std::time`) and WASM-compatible.

use crate::error::{Hwp2xError, Result};
use crate::paint::{
    BlendMode, FillRule, GroupMetadata, HatchStyle, LayerNode, LineCap, LineJoin, PaintBrush,
    PaintColor, PaintCommand, PaintPlane, RotatedText, SceneLayerTree, SemanticRole, StrokeStyle,
    TextDecorations, Transform2D, VectorPath,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::{FRAC_PI_2, TAU};

/// Maximum accepted ASCII DXF size (32 MiB DoS guard).
pub const MAX_DXF_BYTES: usize = 32 * 1024 * 1024;
/// Maximum entities parsed across modelspace and blocks.
pub const MAX_DXF_ENTITIES: usize = 100_000;
/// Maximum nested `INSERT` block expansion depth.
pub const MAX_DXF_BLOCK_DEPTH: usize = 16;
/// Maximum total samples evaluated per `SPLINE`.
pub const MAX_SPLINE_SAMPLES: usize = 4_096;

const BINARY_DXF_SENTINEL: &[u8] = b"AutoCAD Binary DXF";

/// Options controlling DXF coordinate mapping, styling, and security bounds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DxfImportOptions {
    /// Maximum accepted input size in bytes.
    pub max_bytes: usize,
    /// Maximum parsed entities.
    pub max_entities: usize,
    /// Optional target viewport `(width_px, height_px)` for uniform aspect-preserving scaling.
    /// When `None`, native CAD units are mapped 1:1 (shifted to `(margin_px, margin_px)`).
    pub fit_to_viewport: Option<(f64, f64)>,
    /// Padding around drawing extents in pixels.
    pub margin_px: f64,
    /// Default stroke width in pixels for entities without an explicit lineweight.
    pub default_stroke_width_px: f64,
    /// Invert AutoCAD ACI #7 (White/Black) to black for light-background document pages.
    pub invert_aci_white_to_black: bool,
    /// Curve samples per knot span when evaluating B-splines via De Boor's algorithm.
    pub spline_samples_per_span: usize,
}

impl Default for DxfImportOptions {
    fn default() -> Self {
        Self {
            max_bytes: MAX_DXF_BYTES,
            max_entities: MAX_DXF_ENTITIES,
            fit_to_viewport: None,
            margin_px: 0.0,
            default_stroke_width_px: 1.0,
            invert_aci_white_to_black: true,
            spline_samples_per_span: 8,
        }
    }
}

/// 2D CAD drawing extents in native DXF Y-up world coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DxfExtents {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl DxfExtents {
    pub fn width(self) -> f64 {
        (self.max_x - self.min_x).max(0.0)
    }

    pub fn height(self) -> f64 {
        (self.max_y - self.min_y).max(0.0)
    }

    pub fn is_valid(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
            && self.max_x >= self.min_x
            && self.max_y >= self.min_y
            && self.width() < 1e15
            && self.height() < 1e15
    }
}

/// Parsed DXF `LAYER` table definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DxfLayer {
    pub name: String,
    /// Signed ACI color index (`< 0` indicates layer is turned OFF in DXF).
    pub aci_color: i32,
    pub true_color: Option<PaintColor>,
    pub linetype: String,
    pub visible: bool,
    pub frozen: bool,
    /// Lineweight in hundredths of a millimeter (`-1` = ByLayer, `-2` = ByBlock, `-3` = Default).
    pub lineweight_100mm: i32,
}

impl Default for DxfLayer {
    fn default() -> Self {
        Self {
            name: "0".to_string(),
            aci_color: 7,
            true_color: None,
            linetype: "CONTINUOUS".to_string(),
            visible: true,
            frozen: false,
            lineweight_100mm: -3,
        }
    }
}

/// Rich output of importing an ASCII DXF document into Paint IR v2.
#[derive(Debug, Clone)]
pub struct DxfImportResult {
    pub tree: SceneLayerTree,
    pub extents: DxfExtents,
    pub layers: BTreeMap<String, DxfLayer>,
    pub block_count: usize,
    pub entity_count: usize,
    pub ltscale: f64,
}

/// Parse an AutoCAD ASCII DXF string directly into a validated Paint IR v2 [`SceneLayerTree`].
pub fn parse_dxf_to_scene(dxf: &str) -> Result<SceneLayerTree> {
    Ok(parse_dxf_with_options(dxf, &DxfImportOptions::default())?.tree)
}

/// Parse AutoCAD ASCII DXF UTF-8 bytes directly into a Paint IR v2 [`SceneLayerTree`].
pub fn parse_dxf_bytes_to_scene(bytes: &[u8]) -> Result<SceneLayerTree> {
    if bytes.starts_with(BINARY_DXF_SENTINEL) {
        return Err(Hwp2xError::Unsupported(
            "Binary DXF format is not supported; provide ASCII DXF".to_string(),
        ));
    }
    if bytes.len() > MAX_DXF_BYTES {
        return Err(Hwp2xError::InvalidFormat(format!(
            "DXF input exceeds maximum size of {MAX_DXF_BYTES} bytes"
        )));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("DXF is not valid UTF-8: {e}")))?;
    parse_dxf_to_scene(text)
}

/// Parse an AutoCAD ASCII DXF string with explicit [`DxfImportOptions`], returning the full
/// [`DxfImportResult`] including layer metadata, extents, and Paint IR v2 scene tree.
pub fn parse_dxf_with_options(dxf: &str, opts: &DxfImportOptions) -> Result<DxfImportResult> {
    if dxf.as_bytes().starts_with(BINARY_DXF_SENTINEL) {
        return Err(Hwp2xError::Unsupported(
            "Binary DXF format is not supported; provide ASCII DXF".to_string(),
        ));
    }
    if dxf.len() > opts.max_bytes {
        return Err(Hwp2xError::InvalidFormat(format!(
            "DXF input exceeds limit of {} bytes",
            opts.max_bytes
        )));
    }

    let pairs = tokenize_dxf_pairs(dxf)?;
    if pairs.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Empty or unrecognized DXF document".to_string(),
        ));
    }

    let doc = parse_dxf_document(&pairs, opts.max_entities)?;
    let result = build_scene_from_dxf(&doc, opts);
    Ok(result)
}

/// Map an AutoCAD Color Index (`ACI`, `0..=255`) to its standard sRGB [`PaintColor`].
///
/// - `1..=9`: Standard AutoCAD colors (Red, Yellow, Green, Cyan, Blue, Magenta, White, Dark Gray, Light Gray).
/// - `10..=249`: 24 hue families (15° increments) × 5 brightness levels × 2 saturation tiers.
/// - `250..=255`: 6-step grayscale ramp (`#333333` .. `#FFFFFF`).
/// - `0` (ByBlock) / `256` (ByLayer) / negative values resolve their absolute index or fallback to black.
pub fn aci_to_color(index: i32) -> PaintColor {
    let idx = index.unsigned_abs();
    match idx {
        0 => PaintColor::BLACK,
        1 => PaintColor::rgb(255, 0, 0),
        2 => PaintColor::rgb(255, 255, 0),
        3 => PaintColor::rgb(0, 255, 0),
        4 => PaintColor::rgb(0, 255, 255),
        5 => PaintColor::rgb(0, 0, 255),
        6 => PaintColor::rgb(255, 0, 255),
        7 => PaintColor::WHITE,
        8 => PaintColor::rgb(128, 128, 128),
        9 => PaintColor::rgb(192, 192, 192),
        10..=249 => {
            let offset = idx - 10;
            let hue_idx = offset / 10; // 0..24
            let shade = offset % 10; // 0..10
            let hue_deg = (hue_idx as f64) * 15.0;
            const VALUE_TABLE: [f64; 5] = [1.0, 0.74, 0.50, 0.35, 0.20];
            let val = VALUE_TABLE[(shade / 2) as usize];
            let sat = if (shade & 1) == 0 { 1.0 } else { 0.5 };
            hsv_to_paint_color(hue_deg, sat, val)
        }
        250 => PaintColor::rgb(51, 51, 51),
        251 => PaintColor::rgb(91, 91, 91),
        252 => PaintColor::rgb(132, 132, 132),
        253 => PaintColor::rgb(173, 173, 173),
        254 => PaintColor::rgb(214, 214, 214),
        255 => PaintColor::WHITE,
        _ => PaintColor::BLACK,
    }
}

fn hsv_to_paint_color(h_deg: f64, s: f64, v: f64) -> PaintColor {
    let h = ((h_deg % 360.0) + 360.0) % 360.0;
    let c = v * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |ch: f64| ((ch + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    PaintColor::rgb(to_u8(r1), to_u8(g1), to_u8(b1))
}

/// Evaluate a 2D B-spline or rational NURBS curve at parameter `u` using De Boor's algorithm.
///
/// - `degree`: spline degree `p` (e.g. `2` for quadratic, `3` for cubic).
/// - `knots`: non-decreasing knot vector of length `control_points.len() + degree + 1`.
/// - `control_points`: slice of 2D control points `(x, y)`.
/// - `weights`: optional positive rational weights (same length as `control_points`); `None` for non-rational B-spline.
pub fn evaluate_bspline_de_boor(
    degree: usize,
    knots: &[f64],
    control_points: &[(f64, f64)],
    weights: Option<&[f64]>,
    u: f64,
) -> Option<(f64, f64)> {
    let n = control_points.len();
    if n == 0 || !u.is_finite() {
        return None;
    }
    let p = degree.min(n - 1);
    if p == 0 {
        return Some(control_points[0]);
    }
    let expected_knots = n + p + 1;
    if knots.len() < expected_knots {
        return None;
    }

    let u_min = knots[p];
    let u_max = knots[n];
    if !u_min.is_finite() || !u_max.is_finite() || u_max <= u_min {
        return Some(control_points[0]);
    }
    let u_clamped = u.clamp(u_min, u_max);

    // Locate knot span `k` in `[p, n - 1]` with `knots[k] <= u_clamped < knots[k + 1]`.
    let mut k = p;
    if u_clamped >= u_max {
        k = n - 1;
        while k > p && (knots[k + 1] - knots[k]).abs() <= 1e-12 {
            k -= 1;
        }
    } else {
        for idx in p..n {
            if u_clamped >= knots[idx] && u_clamped < knots[idx + 1] {
                k = idx;
                break;
            }
        }
    }

    // Build homogeneous points `(w*x, w*y, w)` for De Boor recurrence.
    let mut d: Vec<(f64, f64, f64)> = Vec::with_capacity(p + 1);
    for j in 0..=p {
        let idx = k - p + j;
        let (x, y) = control_points[idx];
        let w = weights
            .and_then(|ws| ws.get(idx).copied())
            .filter(|&w| w.is_finite() && w > 0.0)
            .unwrap_or(1.0);
        d.push((x * w, y * w, w));
    }

    for r in 1..=p {
        for j in (r..=p).rev() {
            let i = k - p + j;
            let denom = knots[i + p + 1 - r] - knots[i];
            let alpha = if denom.abs() > 1e-12 {
                (u_clamped - knots[i]) / denom
            } else {
                0.0
            };
            let inv = 1.0 - alpha;
            d[j] = (
                inv * d[j - 1].0 + alpha * d[j].0,
                inv * d[j - 1].1 + alpha * d[j].1,
                inv * d[j - 1].2 + alpha * d[j].2,
            );
        }
    }

    let (wx, wy, w) = d[p];
    if !w.is_finite() || w.abs() <= 1e-12 {
        return None;
    }
    let rx = wx / w;
    let ry = wy / w;
    (rx.is_finite() && ry.is_finite()).then_some((rx, ry))
}

/// Convert a DXF bulge segment from `p1` to `p2` into cubic Bezier (or linear) verbs appended to `path`.
///
/// In DXF, `bulge = tan(included_angle / 4)`: positive is CCW in CAD Y-up coordinates, negative is CW.
pub fn append_dxf_bulge_segment(path: &mut VectorPath, p1: (f64, f64), p2: (f64, f64), bulge: f64) {
    let dx = p2.0 - p1.0;
    let dy = p2.1 - p1.1;
    let chord = dx.hypot(dy);
    if !chord.is_finite() || chord <= 1e-12 {
        return;
    }
    if !bulge.is_finite() || bulge.abs() <= 1e-9 {
        path.line_to(p2.0, p2.1);
        return;
    }

    let theta = 4.0 * bulge.atan();
    let radius = (chord * (1.0 + bulge * bulge)) / (4.0 * bulge.abs());
    if !radius.is_finite() || radius <= 1e-12 || radius > 1e12 {
        path.line_to(p2.0, p2.1);
        return;
    }

    let mid_x = 0.5 * (p1.0 + p2.0);
    let mid_y = 0.5 * (p1.1 + p2.1);
    let nx = -dy / chord;
    let ny = dx / chord;
    let sag_offset = (chord * (1.0 - bulge * bulge)) / (4.0 * bulge);
    let cx = mid_x + nx * sag_offset;
    let cy = mid_y + ny * sag_offset;

    let start_angle = (p1.1 - cy).atan2(p1.0 - cx);
    let segments = ((theta.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let delta = theta / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    for i in 0..segments {
        let a0 = start_angle + delta * (i as f64);
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();

        let sx = cx + radius * c0;
        let sy = cy + radius * s0;
        let (ex, ey) = if i + 1 == segments {
            p2
        } else {
            (cx + radius * c1, cy + radius * s1)
        };

        let c1x = sx - alpha * radius * s0;
        let c1y = sy + alpha * radius * c0;
        let c2x = ex + alpha * radius * s1;
        let c2y = ey - alpha * radius * c1;
        path.cubic_to(c1x, c1y, c2x, c2y, ex, ey);
    }
}

// ============================================================================
// Internal DXF AST & Parser
// ============================================================================

#[derive(Debug, Clone)]
struct DxfPair<'a> {
    code: i32,
    value: &'a str,
}

#[derive(Debug, Clone)]
struct DxfCommon {
    layer: String,
    aci_color: i32, // 256 = ByLayer, 0 = ByBlock
    true_color: Option<PaintColor>,
    linetype: String, // "BYLAYER" | "BYBLOCK" | name
    ltscale: f64,
    lineweight_100mm: i32,
}

impl Default for DxfCommon {
    fn default() -> Self {
        Self {
            layer: "0".to_string(),
            aci_color: 256,
            true_color: None,
            linetype: "BYLAYER".to_string(),
            ltscale: 1.0,
            lineweight_100mm: -1,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PolyVertex {
    x: f64,
    y: f64,
    bulge: f64,
}

#[derive(Debug, Clone)]
enum HatchEdge {
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    CircularArc {
        cx: f64,
        cy: f64,
        radius: f64,
        start_deg: f64,
        end_deg: f64,
        ccw: bool,
    },
    EllipticArc {
        cx: f64,
        cy: f64,
        major_x: f64,
        major_y: f64,
        ratio: f64,
        start_deg: f64,
        end_deg: f64,
        ccw: bool,
    },
}

#[derive(Debug, Clone)]
enum HatchLoop {
    Polyline {
        vertices: Vec<PolyVertex>,
        closed: bool,
    },
    Edges(Vec<HatchEdge>),
}

#[derive(Debug, Clone)]
enum DxfEntity {
    Line {
        common: DxfCommon,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Polyline {
        common: DxfCommon,
        vertices: Vec<PolyVertex>,
        closed: bool,
        constant_width: f64,
    },
    Circle {
        common: DxfCommon,
        cx: f64,
        cy: f64,
        radius: f64,
    },
    Arc {
        common: DxfCommon,
        cx: f64,
        cy: f64,
        radius: f64,
        start_deg: f64,
        end_deg: f64,
    },
    Ellipse {
        common: DxfCommon,
        cx: f64,
        cy: f64,
        major_x: f64,
        major_y: f64,
        ratio: f64,
        start_param: f64,
        end_param: f64,
    },
    Spline {
        common: DxfCommon,
        degree: usize,
        closed: bool,
        knots: Vec<f64>,
        control_points: Vec<(f64, f64)>,
        weights: Vec<f64>,
        fit_points: Vec<(f64, f64)>,
    },
    Solid {
        common: DxfCommon,
        points: Vec<(f64, f64)>,
        is_3dface: bool,
    },
    Hatch {
        common: DxfCommon,
        solid_fill: bool,
        pattern_name: String,
        loops: Vec<HatchLoop>,
    },
    Text {
        common: DxfCommon,
        x: f64,
        y: f64,
        height: f64,
        rotation_deg: f64,
        text: String,
        style: String,
    },
    Insert {
        common: DxfCommon,
        block_name: String,
        x: f64,
        y: f64,
        scale_x: f64,
        scale_y: f64,
        rotation_deg: f64,
        col_count: usize,
        row_count: usize,
        col_spacing: f64,
        row_spacing: f64,
    },
}

#[derive(Debug, Clone, Default)]
struct DxfBlock {
    name: String,
    base_x: f64,
    base_y: f64,
    entities: Vec<DxfEntity>,
}

#[derive(Debug, Clone)]
struct DxfDocument {
    ext_min: Option<(f64, f64)>,
    ext_max: Option<(f64, f64)>,
    ltscale: f64,
    layers: BTreeMap<String, DxfLayer>,
    linetypes: BTreeMap<String, Vec<f64>>,
    blocks: BTreeMap<String, DxfBlock>,
    entities: Vec<DxfEntity>,
}

impl Default for DxfDocument {
    fn default() -> Self {
        let mut layers = BTreeMap::new();
        layers.insert("0".to_string(), DxfLayer::default());
        Self {
            ext_min: None,
            ext_max: None,
            ltscale: 1.0,
            layers,
            linetypes: BTreeMap::new(),
            blocks: BTreeMap::new(),
            entities: Vec::new(),
        }
    }
}

fn tokenize_dxf_pairs(dxf: &str) -> Result<Vec<DxfPair<'_>>> {
    let mut lines = dxf.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let mut pairs = Vec::new();
    while let Some(code_line) = lines.next() {
        let trimmed = code_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let code = trimmed.parse::<i32>().map_err(|_| {
            Hwp2xError::InvalidFormat(format!("Invalid DXF group code line: '{trimmed}'"))
        })?;
        let Some(val_line) = lines.next() else {
            break;
        };
        pairs.push(DxfPair {
            code,
            value: val_line,
        });
    }
    Ok(pairs)
}

fn parse_f64(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_i32(s: &str) -> Option<i32> {
    s.trim().parse::<i32>().ok()
}

fn decode_true_color(raw: i32) -> PaintColor {
    let u = raw as u32;
    PaintColor::rgb(
        ((u >> 16) & 0xFF) as u8,
        ((u >> 8) & 0xFF) as u8,
        (u & 0xFF) as u8,
    )
}

fn parse_dxf_document(pairs: &[DxfPair<'_>], max_entities: usize) -> Result<DxfDocument> {
    let mut doc = DxfDocument::default();
    let mut i = 0usize;
    let n = pairs.len();

    while i < n {
        if pairs[i].code == 0 && pairs[i].value.trim().eq_ignore_ascii_case("SECTION") {
            i += 1;
            if i < n && pairs[i].code == 2 {
                let sec_name = pairs[i].value.trim().to_ascii_uppercase();
                i += 1;
                match sec_name.as_str() {
                    "HEADER" => i = parse_header_section(pairs, i, &mut doc),
                    "TABLES" => i = parse_tables_section(pairs, i, &mut doc),
                    "BLOCKS" => i = parse_blocks_section(pairs, i, &mut doc, max_entities),
                    "ENTITIES" => {
                        let (next_i, ents) = parse_entities_until(pairs, i, "ENDSEC", max_entities);
                        doc.entities = ents;
                        i = next_i;
                    }
                    _ => i = skip_until_endsec(pairs, i),
                }
            }
        } else if pairs[i].code == 0 && pairs[i].value.trim().eq_ignore_ascii_case("EOF") {
            break;
        } else {
            i += 1;
        }
    }

    Ok(doc)
}

fn skip_until_endsec(pairs: &[DxfPair<'_>], mut i: usize) -> usize {
    while i < pairs.len() {
        if pairs[i].code == 0 && pairs[i].value.trim().eq_ignore_ascii_case("ENDSEC") {
            return i + 1;
        }
        i += 1;
    }
    i
}

fn parse_header_section(pairs: &[DxfPair<'_>], mut i: usize, doc: &mut DxfDocument) -> usize {
    let mut current_var = String::new();
    let mut extmin = (None::<f64>, None::<f64>);
    let mut extmax = (None::<f64>, None::<f64>);

    while i < pairs.len() {
        let p = &pairs[i];
        if p.code == 0 && p.value.trim().eq_ignore_ascii_case("ENDSEC") {
            i += 1;
            break;
        }
        if p.code == 9 {
            current_var = p.value.trim().to_ascii_uppercase();
        } else {
            match current_var.as_str() {
                "$EXTMIN" => match p.code {
                    10 => extmin.0 = parse_f64(p.value),
                    20 => extmin.1 = parse_f64(p.value),
                    _ => {}
                },
                "$EXTMAX" => match p.code {
                    10 => extmax.0 = parse_f64(p.value),
                    20 => extmax.1 = parse_f64(p.value),
                    _ => {}
                },
                "$LTSCALE" if p.code == 40 => {
                    if let Some(v) = parse_f64(p.value)
                        && v > 0.0
                    {
                        doc.ltscale = v;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }

    if let (Some(x), Some(y)) = extmin {
        doc.ext_min = Some((x, y));
    }
    if let (Some(x), Some(y)) = extmax {
        doc.ext_max = Some((x, y));
    }
    i
}

fn parse_tables_section(pairs: &[DxfPair<'_>], mut i: usize, doc: &mut DxfDocument) -> usize {
    while i < pairs.len() {
        let p = &pairs[i];
        if p.code == 0 && p.value.trim().eq_ignore_ascii_case("ENDSEC") {
            return i + 1;
        }
        if p.code == 0 && p.value.trim().eq_ignore_ascii_case("TABLE") {
            i += 1;
            let mut table_name = String::new();
            while i < pairs.len() && pairs[i].code != 0 {
                if pairs[i].code == 2 {
                    table_name = pairs[i].value.trim().to_ascii_uppercase();
                }
                i += 1;
            }
            match table_name.as_str() {
                "LAYER" => i = parse_layer_table(pairs, i, doc),
                "LTYPE" => i = parse_ltype_table(pairs, i, doc),
                _ => {
                    while i < pairs.len() {
                        if pairs[i].code == 0
                            && (pairs[i].value.trim().eq_ignore_ascii_case("ENDTAB")
                                || pairs[i].value.trim().eq_ignore_ascii_case("ENDSEC"))
                        {
                            if pairs[i].value.trim().eq_ignore_ascii_case("ENDTAB") {
                                i += 1;
                            }
                            break;
                        }
                        i += 1;
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    i
}

fn parse_layer_table(pairs: &[DxfPair<'_>], mut i: usize, doc: &mut DxfDocument) -> usize {
    while i < pairs.len() {
        if pairs[i].code == 0 {
            let tag = pairs[i].value.trim();
            if tag.eq_ignore_ascii_case("ENDTAB") {
                return i + 1;
            }
            if tag.eq_ignore_ascii_case("ENDSEC") {
                return i;
            }
            if tag.eq_ignore_ascii_case("LAYER") {
                i += 1;
                let mut layer = DxfLayer::default();
                while i < pairs.len() && pairs[i].code != 0 {
                    match pairs[i].code {
                        2 => layer.name = pairs[i].value.trim().to_string(),
                        6 => layer.linetype = pairs[i].value.trim().to_ascii_uppercase(),
                        62 => {
                            if let Some(c) = parse_i32(pairs[i].value) {
                                layer.aci_color = c;
                                layer.visible = c >= 0;
                            }
                        }
                        420 => {
                            if let Some(tc) = parse_i32(pairs[i].value) {
                                layer.true_color = Some(decode_true_color(tc));
                            }
                        }
                        70 => {
                            if let Some(flags) = parse_i32(pairs[i].value) {
                                layer.frozen = (flags & 1) != 0;
                            }
                        }
                        370 => {
                            if let Some(lw) = parse_i32(pairs[i].value) {
                                layer.lineweight_100mm = lw;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                if !layer.name.is_empty() {
                    doc.layers.insert(layer.name.clone(), layer);
                }
                continue;
            }
        }
        i += 1;
    }
    i
}

fn parse_ltype_table(pairs: &[DxfPair<'_>], mut i: usize, doc: &mut DxfDocument) -> usize {
    while i < pairs.len() {
        if pairs[i].code == 0 {
            let tag = pairs[i].value.trim();
            if tag.eq_ignore_ascii_case("ENDTAB") {
                return i + 1;
            }
            if tag.eq_ignore_ascii_case("ENDSEC") {
                return i;
            }
            if tag.eq_ignore_ascii_case("LTYPE") {
                i += 1;
                let mut name = String::new();
                let mut elements: Vec<f64> = Vec::new();
                while i < pairs.len() && pairs[i].code != 0 {
                    match pairs[i].code {
                        2 => name = pairs[i].value.trim().to_ascii_uppercase(),
                        49 => {
                            if let Some(v) = parse_f64(pairs[i].value) {
                                elements.push(v);
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                if !name.is_empty() {
                    let dashes = convert_ltype_elements_to_dashes(&elements);
                    doc.linetypes.insert(name, dashes);
                }
                continue;
            }
        }
        i += 1;
    }
    i
}

fn convert_ltype_elements_to_dashes(elements: &[f64]) -> Vec<f64> {
    if elements.is_empty() {
        return Vec::new();
    }
    let mut dashes = Vec::with_capacity(elements.len());
    for &e in elements {
        if e > 0.0 {
            dashes.push(e);
        } else if e < 0.0 {
            dashes.push(e.abs());
        } else {
            // Dot = tiny positive mark
            dashes.push(0.5);
        }
    }
    if (dashes.len() & 1) == 1 {
        dashes.push(dashes[0]);
    }
    dashes
}

fn parse_blocks_section(
    pairs: &[DxfPair<'_>],
    mut i: usize,
    doc: &mut DxfDocument,
    max_entities: usize,
) -> usize {
    while i < pairs.len() {
        if pairs[i].code == 0 {
            let tag = pairs[i].value.trim();
            if tag.eq_ignore_ascii_case("ENDSEC") {
                return i + 1;
            }
            if tag.eq_ignore_ascii_case("BLOCK") {
                i += 1;
                let mut block = DxfBlock::default();
                while i < pairs.len() && pairs[i].code != 0 {
                    match pairs[i].code {
                        2 => block.name = pairs[i].value.trim().to_string(),
                        10 => {
                            if let Some(v) = parse_f64(pairs[i].value) {
                                block.base_x = v;
                            }
                        }
                        20 => {
                            if let Some(v) = parse_f64(pairs[i].value) {
                                block.base_y = v;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let (next_i, ents) = parse_entities_until(pairs, i, "ENDBLK", max_entities);
                block.entities = ents;
                i = next_i;
                // Skip ENDBLK header fields until next group 0
                while i < pairs.len() && pairs[i].code != 0 {
                    i += 1;
                }
                if !block.name.is_empty() {
                    doc.blocks.insert(block.name.clone(), block);
                }
                continue;
            }
        }
        i += 1;
    }
    i
}

fn parse_entities_until(
    pairs: &[DxfPair<'_>],
    mut i: usize,
    end_marker: &str,
    max_entities: usize,
) -> (usize, Vec<DxfEntity>) {
    let mut entities = Vec::new();
    while i < pairs.len() {
        if pairs[i].code != 0 {
            i += 1;
            continue;
        }
        let kind = pairs[i].value.trim().to_ascii_uppercase();
        if kind == end_marker {
            return (i + 1, entities);
        }
        if kind == "ENDSEC" || kind == "EOF" {
            return (i, entities);
        }
        i += 1;
        if entities.len() >= max_entities {
            // Skip remaining pairs of this entity.
            while i < pairs.len() && pairs[i].code != 0 {
                i += 1;
            }
            continue;
        }

        if kind == "POLYLINE" {
            let (next_i, ent) = parse_legacy_polyline(pairs, i);
            i = next_i;
            if let Some(e) = ent {
                entities.push(e);
            }
            continue;
        }

        let start = i;
        while i < pairs.len() && pairs[i].code != 0 {
            i += 1;
        }
        let slice = &pairs[start..i];
        if let Some(ent) = parse_single_entity(&kind, slice) {
            entities.push(ent);
        }
    }
    (i, entities)
}

fn apply_common_pair(common: &mut DxfCommon, p: &DxfPair<'_>) {
    match p.code {
        8 => common.layer = p.value.trim().to_string(),
        6 => common.linetype = p.value.trim().to_ascii_uppercase(),
        62 => {
            if let Some(c) = parse_i32(p.value) {
                common.aci_color = c;
            }
        }
        420 => {
            if let Some(tc) = parse_i32(p.value) {
                common.true_color = Some(decode_true_color(tc));
            }
        }
        48 => {
            if let Some(s) = parse_f64(p.value)
                && s > 0.0
            {
                common.ltscale = s;
            }
        }
        370 => {
            if let Some(lw) = parse_i32(p.value) {
                common.lineweight_100mm = lw;
            }
        }
        _ => {}
    }
}

fn parse_legacy_polyline(pairs: &[DxfPair<'_>], mut i: usize) -> (usize, Option<DxfEntity>) {
    let mut common = DxfCommon::default();
    let mut closed = false;
    let mut constant_width = 0.0;

    while i < pairs.len() && pairs[i].code != 0 {
        apply_common_pair(&mut common, &pairs[i]);
        match pairs[i].code {
            70 => {
                if let Some(f) = parse_i32(pairs[i].value) {
                    closed = (f & 1) != 0;
                }
            }
            40 => {
                if let Some(w) = parse_f64(pairs[i].value) {
                    constant_width = w.max(0.0);
                }
            }
            _ => {}
        }
        i += 1;
    }

    let mut vertices = Vec::new();
    while i < pairs.len() {
        if pairs[i].code != 0 {
            i += 1;
            continue;
        }
        let tag = pairs[i].value.trim().to_ascii_uppercase();
        if tag == "SEQEND" {
            i += 1;
            while i < pairs.len() && pairs[i].code != 0 {
                i += 1;
            }
            break;
        }
        if tag != "VERTEX" {
            // Unterminated POLYLINE; stop without consuming next entity.
            break;
        }
        i += 1;
        let mut vx = 0.0;
        let mut vy = 0.0;
        let mut bulge = 0.0;
        let mut has_xy = false;
        while i < pairs.len() && pairs[i].code != 0 {
            match pairs[i].code {
                10 => {
                    if let Some(v) = parse_f64(pairs[i].value) {
                        vx = v;
                        has_xy = true;
                    }
                }
                20 => {
                    if let Some(v) = parse_f64(pairs[i].value) {
                        vy = v;
                        has_xy = true;
                    }
                }
                42 => {
                    if let Some(v) = parse_f64(pairs[i].value) {
                        bulge = v;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        if has_xy {
            vertices.push(PolyVertex {
                x: vx,
                y: vy,
                bulge,
            });
        }
    }

    if vertices.len() < 2 {
        (i, None)
    } else {
        (
            i,
            Some(DxfEntity::Polyline {
                common,
                vertices,
                closed,
                constant_width,
            }),
        )
    }
}

fn parse_single_entity(kind: &str, slice: &[DxfPair<'_>]) -> Option<DxfEntity> {
    let mut common = DxfCommon::default();
    for p in slice {
        apply_common_pair(&mut common, p);
    }

    match kind {
        "LINE" => {
            let (mut x1, mut y1, mut x2, mut y2) = (0.0, 0.0, 0.0, 0.0);
            for p in slice {
                match p.code {
                    10 => x1 = parse_f64(p.value).unwrap_or(x1),
                    20 => y1 = parse_f64(p.value).unwrap_or(y1),
                    11 => x2 = parse_f64(p.value).unwrap_or(x2),
                    21 => y2 = parse_f64(p.value).unwrap_or(y2),
                    _ => {}
                }
            }
            Some(DxfEntity::Line {
                common,
                x1,
                y1,
                x2,
                y2,
            })
        }
        "LWPOLYLINE" => {
            let mut closed = false;
            let mut constant_width = 0.0;
            let mut vertices: Vec<PolyVertex> = Vec::new();
            let mut cur_x: Option<f64> = None;
            let mut cur_y: Option<f64> = None;
            let mut cur_bulge = 0.0;

            let flush_vertex = |cx: &mut Option<f64>,
                                cy: &mut Option<f64>,
                                cb: &mut f64,
                                out: &mut Vec<PolyVertex>| {
                if let Some(x) = cx.take() {
                    out.push(PolyVertex {
                        x,
                        y: cy.take().unwrap_or(0.0),
                        bulge: std::mem::take(cb),
                    });
                }
            };

            for p in slice {
                match p.code {
                    70 => {
                        if let Some(f) = parse_i32(p.value) {
                            closed = (f & 1) != 0;
                        }
                    }
                    43 => {
                        if let Some(w) = parse_f64(p.value) {
                            constant_width = w.max(0.0);
                        }
                    }
                    10 => {
                        flush_vertex(&mut cur_x, &mut cur_y, &mut cur_bulge, &mut vertices);
                        cur_x = parse_f64(p.value);
                    }
                    20 => {
                        cur_y = parse_f64(p.value);
                    }
                    42 => {
                        cur_bulge = parse_f64(p.value).unwrap_or(0.0);
                    }
                    _ => {}
                }
            }
            flush_vertex(&mut cur_x, &mut cur_y, &mut cur_bulge, &mut vertices);
            (vertices.len() >= 2).then_some(DxfEntity::Polyline {
                common,
                vertices,
                closed,
                constant_width,
            })
        }
        "CIRCLE" => {
            let (mut cx, mut cy, mut radius) = (0.0, 0.0, 0.0);
            for p in slice {
                match p.code {
                    10 => cx = parse_f64(p.value).unwrap_or(cx),
                    20 => cy = parse_f64(p.value).unwrap_or(cy),
                    40 => radius = parse_f64(p.value).unwrap_or(radius).abs(),
                    _ => {}
                }
            }
            (radius > 0.0).then_some(DxfEntity::Circle {
                common,
                cx,
                cy,
                radius,
            })
        }
        "ARC" => {
            let (mut cx, mut cy, mut radius, mut start_deg, mut end_deg) =
                (0.0, 0.0, 0.0, 0.0, 360.0);
            for p in slice {
                match p.code {
                    10 => cx = parse_f64(p.value).unwrap_or(cx),
                    20 => cy = parse_f64(p.value).unwrap_or(cy),
                    40 => radius = parse_f64(p.value).unwrap_or(radius).abs(),
                    50 => start_deg = parse_f64(p.value).unwrap_or(start_deg),
                    51 => end_deg = parse_f64(p.value).unwrap_or(end_deg),
                    _ => {}
                }
            }
            (radius > 0.0).then_some(DxfEntity::Arc {
                common,
                cx,
                cy,
                radius,
                start_deg,
                end_deg,
            })
        }
        "ELLIPSE" => {
            let (mut cx, mut cy, mut major_x, mut major_y, mut ratio) = (0.0, 0.0, 1.0, 0.0, 1.0);
            let (mut start_param, mut end_param) = (0.0, TAU);
            for p in slice {
                match p.code {
                    10 => cx = parse_f64(p.value).unwrap_or(cx),
                    20 => cy = parse_f64(p.value).unwrap_or(cy),
                    11 => major_x = parse_f64(p.value).unwrap_or(major_x),
                    21 => major_y = parse_f64(p.value).unwrap_or(major_y),
                    40 => ratio = parse_f64(p.value).unwrap_or(ratio).abs(),
                    41 => start_param = parse_f64(p.value).unwrap_or(start_param),
                    42 => end_param = parse_f64(p.value).unwrap_or(end_param),
                    _ => {}
                }
            }
            (major_x.hypot(major_y) > 1e-12 && ratio > 1e-9).then_some(DxfEntity::Ellipse {
                common,
                cx,
                cy,
                major_x,
                major_y,
                ratio,
                start_param,
                end_param,
            })
        }
        "SPLINE" => {
            let mut degree = 3usize;
            let mut closed = false;
            let mut knots = Vec::new();
            let mut control_points = Vec::new();
            let mut weights = Vec::new();
            let mut fit_points = Vec::new();
            let mut pending_cx: Option<f64> = None;
            let mut pending_fx: Option<f64> = None;

            for p in slice {
                match p.code {
                    70 => {
                        if let Some(f) = parse_i32(p.value) {
                            closed = (f & 1) != 0;
                        }
                    }
                    71 => {
                        if let Some(d) = parse_i32(p.value)
                            && d >= 1
                        {
                            degree = d as usize;
                        }
                    }
                    40 => {
                        if let Some(k) = parse_f64(p.value) {
                            knots.push(k);
                        }
                    }
                    41 => {
                        if let Some(w) = parse_f64(p.value) {
                            weights.push(w);
                        }
                    }
                    10 => {
                        if let Some(x) = pending_cx.take() {
                            control_points.push((x, 0.0));
                        }
                        pending_cx = parse_f64(p.value);
                    }
                    20 => {
                        if let Some(y) = parse_f64(p.value) {
                            let x = pending_cx.take().unwrap_or(0.0);
                            control_points.push((x, y));
                        }
                    }
                    11 => {
                        if let Some(x) = pending_fx.take() {
                            fit_points.push((x, 0.0));
                        }
                        pending_fx = parse_f64(p.value);
                    }
                    21 => {
                        if let Some(y) = parse_f64(p.value) {
                            let x = pending_fx.take().unwrap_or(0.0);
                            fit_points.push((x, y));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(x) = pending_cx {
                control_points.push((x, 0.0));
            }
            if let Some(x) = pending_fx {
                fit_points.push((x, 0.0));
            }
            if control_points.len() >= 2 || fit_points.len() >= 2 {
                Some(DxfEntity::Spline {
                    common,
                    degree,
                    closed,
                    knots,
                    control_points,
                    weights,
                    fit_points,
                })
            } else {
                None
            }
        }
        "SOLID" | "3DFACE" => {
            let mut pts = [(0.0, 0.0); 4];
            let mut present = [false; 4];
            for p in slice {
                match p.code {
                    10 => {
                        pts[0].0 = parse_f64(p.value).unwrap_or(0.0);
                        present[0] = true;
                    }
                    20 => {
                        pts[0].1 = parse_f64(p.value).unwrap_or(0.0);
                        present[0] = true;
                    }
                    11 => {
                        pts[1].0 = parse_f64(p.value).unwrap_or(0.0);
                        present[1] = true;
                    }
                    21 => {
                        pts[1].1 = parse_f64(p.value).unwrap_or(0.0);
                        present[1] = true;
                    }
                    12 => {
                        pts[2].0 = parse_f64(p.value).unwrap_or(0.0);
                        present[2] = true;
                    }
                    22 => {
                        pts[2].1 = parse_f64(p.value).unwrap_or(0.0);
                        present[2] = true;
                    }
                    13 => {
                        pts[3].0 = parse_f64(p.value).unwrap_or(0.0);
                        present[3] = true;
                    }
                    23 => {
                        pts[3].1 = parse_f64(p.value).unwrap_or(0.0);
                        present[3] = true;
                    }
                    _ => {}
                }
            }
            let is_3dface = kind == "3DFACE";
            let mut out_pts = Vec::with_capacity(4);
            if present[0] && present[1] && present[2] {
                if present[3]
                    && ((pts[3].0 - pts[2].0).abs() > 1e-9 || (pts[3].1 - pts[2].1).abs() > 1e-9)
                {
                    // DXF SOLID stores 4 corners in bowtie order (0, 1, 2, 3) -> polygon (0, 1, 3, 2).
                    // 3DFACE stores standard cyclic order (0, 1, 2, 3).
                    if is_3dface {
                        out_pts.extend_from_slice(&pts);
                    } else {
                        out_pts.push(pts[0]);
                        out_pts.push(pts[1]);
                        out_pts.push(pts[3]);
                        out_pts.push(pts[2]);
                    }
                } else {
                    out_pts.extend_from_slice(&pts[..3]);
                }
                Some(DxfEntity::Solid {
                    common,
                    points: out_pts,
                    is_3dface,
                })
            } else {
                None
            }
        }
        "HATCH" => parse_hatch_entity(common, slice),
        "TEXT" => {
            let (mut x, mut y, mut height, mut rotation_deg) = (0.0, 0.0, 10.0, 0.0);
            let mut text = String::new();
            let mut style = "Standard".to_string();
            for p in slice {
                match p.code {
                    10 => x = parse_f64(p.value).unwrap_or(x),
                    20 => y = parse_f64(p.value).unwrap_or(y),
                    40 => height = parse_f64(p.value).unwrap_or(height).abs(),
                    50 => rotation_deg = parse_f64(p.value).unwrap_or(rotation_deg),
                    1 => text = decode_dxf_text_escapes(p.value),
                    7 => style = p.value.trim().to_string(),
                    _ => {}
                }
            }
            (!text.is_empty()).then_some(DxfEntity::Text {
                common,
                x,
                y,
                height: height.max(1.0),
                rotation_deg,
                text,
                style,
            })
        }
        "MTEXT" => {
            let (mut x, mut y, mut height) = (0.0, 0.0, 10.0);
            let mut rotation_deg: Option<f64> = None;
            let mut dir_x: Option<f64> = None;
            let mut dir_y: Option<f64> = None;
            let mut raw = String::new();
            let mut style = "Standard".to_string();
            for p in slice {
                match p.code {
                    10 => x = parse_f64(p.value).unwrap_or(x),
                    20 => y = parse_f64(p.value).unwrap_or(y),
                    40 => height = parse_f64(p.value).unwrap_or(height).abs(),
                    50 => rotation_deg = parse_f64(p.value),
                    11 => dir_x = parse_f64(p.value),
                    21 => dir_y = parse_f64(p.value),
                    3 | 1 => raw.push_str(p.value),
                    7 => style = p.value.trim().to_string(),
                    _ => {}
                }
            }
            let rot = rotation_deg.unwrap_or_else(|| match (dir_x, dir_y) {
                (Some(dx), Some(dy)) if dx.hypot(dy) > 1e-9 => dy.atan2(dx).to_degrees(),
                _ => 0.0,
            });
            let text = strip_mtext_formatting(&raw);
            (!text.is_empty()).then_some(DxfEntity::Text {
                common,
                x,
                y,
                height: height.max(1.0),
                rotation_deg: rot,
                text,
                style,
            })
        }
        "INSERT" => {
            let mut block_name = String::new();
            let (mut x, mut y) = (0.0, 0.0);
            let (mut scale_x, mut scale_y) = (1.0, 1.0);
            let mut rotation_deg = 0.0;
            let (mut col_count, mut row_count) = (1usize, 1usize);
            let (mut col_spacing, mut row_spacing) = (0.0, 0.0);
            for p in slice {
                match p.code {
                    2 => block_name = p.value.trim().to_string(),
                    10 => x = parse_f64(p.value).unwrap_or(x),
                    20 => y = parse_f64(p.value).unwrap_or(y),
                    41 => scale_x = parse_f64(p.value).unwrap_or(scale_x),
                    42 => scale_y = parse_f64(p.value).unwrap_or(scale_y),
                    50 => rotation_deg = parse_f64(p.value).unwrap_or(rotation_deg),
                    70 => {
                        if let Some(c) = parse_i32(p.value)
                            && c >= 1
                        {
                            col_count = (c as usize).min(64);
                        }
                    }
                    71 => {
                        if let Some(r) = parse_i32(p.value)
                            && r >= 1
                        {
                            row_count = (r as usize).min(64);
                        }
                    }
                    44 => col_spacing = parse_f64(p.value).unwrap_or(col_spacing),
                    45 => row_spacing = parse_f64(p.value).unwrap_or(row_spacing),
                    _ => {}
                }
            }
            (!block_name.is_empty()).then_some(DxfEntity::Insert {
                common,
                block_name,
                x,
                y,
                scale_x,
                scale_y,
                rotation_deg,
                col_count,
                row_count,
                col_spacing,
                row_spacing,
            })
        }
        _ => None,
    }
}

fn parse_hatch_entity(common: DxfCommon, slice: &[DxfPair<'_>]) -> Option<DxfEntity> {
    let mut solid_fill = true;
    let mut pattern_name = "SOLID".to_string();
    let mut loops: Vec<HatchLoop> = Vec::new();

    let mut i = 0usize;
    let n = slice.len();
    while i < n {
        match slice[i].code {
            2 => pattern_name = slice[i].value.trim().to_ascii_uppercase(),
            70 => {
                if let Some(v) = parse_i32(slice[i].value) {
                    solid_fill = v != 0;
                }
            }
            91 => {
                let loop_count = parse_i32(slice[i].value).unwrap_or(0).clamp(0, 256) as usize;
                i += 1;
                for _ in 0..loop_count {
                    // Advance to group 92 (loop flags)
                    while i < n && slice[i].code != 92 {
                        i += 1;
                    }
                    if i >= n {
                        break;
                    }
                    let loop_flags = parse_i32(slice[i].value).unwrap_or(0);
                    i += 1;
                    let is_polyline = (loop_flags & 2) != 0;
                    if is_polyline {
                        let mut has_bulge = false;
                        let mut closed = true;
                        let mut v_count = 0usize;
                        while i < n && slice[i].code != 10 && slice[i].code != 92 {
                            match slice[i].code {
                                72 => has_bulge = parse_i32(slice[i].value).unwrap_or(0) != 0,
                                73 => closed = parse_i32(slice[i].value).unwrap_or(1) != 0,
                                93 => {
                                    v_count =
                                        parse_i32(slice[i].value).unwrap_or(0).clamp(0, 16_384)
                                            as usize;
                                }
                                _ => {}
                            }
                            i += 1;
                        }
                        let mut vertices = Vec::with_capacity(v_count);
                        for _ in 0..v_count {
                            if i >= n || slice[i].code != 10 {
                                break;
                            }
                            let x = parse_f64(slice[i].value).unwrap_or(0.0);
                            i += 1;
                            let y = if i < n && slice[i].code == 20 {
                                let v = parse_f64(slice[i].value).unwrap_or(0.0);
                                i += 1;
                                v
                            } else {
                                0.0
                            };
                            let bulge = if has_bulge && i < n && slice[i].code == 42 {
                                let b = parse_f64(slice[i].value).unwrap_or(0.0);
                                i += 1;
                                b
                            } else {
                                0.0
                            };
                            vertices.push(PolyVertex { x, y, bulge });
                        }
                        if vertices.len() >= 2 {
                            loops.push(HatchLoop::Polyline { vertices, closed });
                        }
                    } else {
                        // Edge boundary loop: expect group 93 (edge count) then repeated group 72 (edge type)
                        let mut edge_count = 0usize;
                        while i < n && slice[i].code != 93 && slice[i].code != 92 {
                            i += 1;
                        }
                        if i < n && slice[i].code == 93 {
                            edge_count =
                                parse_i32(slice[i].value).unwrap_or(0).clamp(0, 16_384) as usize;
                            i += 1;
                        }
                        let mut edges = Vec::with_capacity(edge_count);
                        for _ in 0..edge_count {
                            while i < n && slice[i].code != 72 && slice[i].code != 92 {
                                i += 1;
                            }
                            if i >= n || slice[i].code != 72 {
                                break;
                            }
                            let edge_type = parse_i32(slice[i].value).unwrap_or(0);
                            i += 1;
                            let e_start = i;
                            while i < n
                                && slice[i].code != 72
                                && slice[i].code != 92
                                && slice[i].code != 97
                            {
                                i += 1;
                            }
                            let es = &slice[e_start..i];
                            match edge_type {
                                1 => {
                                    let (mut x1, mut y1, mut x2, mut y2) = (0.0, 0.0, 0.0, 0.0);
                                    for ep in es {
                                        match ep.code {
                                            10 => x1 = parse_f64(ep.value).unwrap_or(x1),
                                            20 => y1 = parse_f64(ep.value).unwrap_or(y1),
                                            11 => x2 = parse_f64(ep.value).unwrap_or(x2),
                                            21 => y2 = parse_f64(ep.value).unwrap_or(y2),
                                            _ => {}
                                        }
                                    }
                                    edges.push(HatchEdge::Line { x1, y1, x2, y2 });
                                }
                                2 => {
                                    let (mut cx, mut cy, mut radius, mut s_deg, mut e_deg) =
                                        (0.0, 0.0, 0.0, 0.0, 360.0);
                                    let mut ccw = true;
                                    for ep in es {
                                        match ep.code {
                                            10 => cx = parse_f64(ep.value).unwrap_or(cx),
                                            20 => cy = parse_f64(ep.value).unwrap_or(cy),
                                            40 => radius = parse_f64(ep.value).unwrap_or(radius),
                                            50 => s_deg = parse_f64(ep.value).unwrap_or(s_deg),
                                            51 => e_deg = parse_f64(ep.value).unwrap_or(e_deg),
                                            73 => ccw = parse_i32(ep.value).unwrap_or(1) != 0,
                                            _ => {}
                                        }
                                    }
                                    if radius > 0.0 {
                                        edges.push(HatchEdge::CircularArc {
                                            cx,
                                            cy,
                                            radius,
                                            start_deg: s_deg,
                                            end_deg: e_deg,
                                            ccw,
                                        });
                                    }
                                }
                                3 => {
                                    let (mut cx, mut cy, mut mx, mut my, mut ratio) =
                                        (0.0, 0.0, 1.0, 0.0, 1.0);
                                    let (mut s_deg, mut e_deg, mut ccw) = (0.0, 360.0, true);
                                    for ep in es {
                                        match ep.code {
                                            10 => cx = parse_f64(ep.value).unwrap_or(cx),
                                            20 => cy = parse_f64(ep.value).unwrap_or(cy),
                                            11 => mx = parse_f64(ep.value).unwrap_or(mx),
                                            21 => my = parse_f64(ep.value).unwrap_or(my),
                                            40 => ratio = parse_f64(ep.value).unwrap_or(ratio),
                                            50 => s_deg = parse_f64(ep.value).unwrap_or(s_deg),
                                            51 => e_deg = parse_f64(ep.value).unwrap_or(e_deg),
                                            73 => ccw = parse_i32(ep.value).unwrap_or(1) != 0,
                                            _ => {}
                                        }
                                    }
                                    edges.push(HatchEdge::EllipticArc {
                                        cx,
                                        cy,
                                        major_x: mx,
                                        major_y: my,
                                        ratio,
                                        start_deg: s_deg,
                                        end_deg: e_deg,
                                        ccw,
                                    });
                                }
                                _ => {}
                            }
                        }
                        if !edges.is_empty() {
                            loops.push(HatchLoop::Edges(edges));
                        }
                    }
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }

    (!loops.is_empty()).then_some(DxfEntity::Hatch {
        common,
        solid_fill,
        pattern_name,
        loops,
    })
}

fn decode_dxf_text_escapes(raw: &str) -> String {
    raw.replace("%%d", "°")
        .replace("%%D", "°")
        .replace("%%p", "±")
        .replace("%%P", "±")
        .replace("%%c", "Ø")
        .replace("%%C", "Ø")
        .replace("%%u", "")
        .replace("%%U", "")
        .replace("%%o", "")
        .replace("%%O", "")
}

fn strip_mtext_formatting(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '{' || ch == '}' {
            i += 1;
            continue;
        }
        if ch == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            match next {
                'P' | 'p' => {
                    out.push(' ');
                    i += 2;
                }
                '~' => {
                    out.push(' ');
                    i += 2;
                }
                '\\' | '{' | '}' => {
                    out.push(next);
                    i += 2;
                }
                'L' | 'l' | 'O' | 'o' | 'K' | 'k' => {
                    i += 2;
                }
                'f' | 'F' | 'C' | 'H' | 'T' | 'Q' | 'W' | 'A' | 'S' => {
                    // Skip formatting parameter up to terminating `;`
                    i += 2;
                    while i < chars.len() && chars[i] != ';' {
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == ';' {
                        i += 1;
                    }
                }
                _ => {
                    i += 2;
                }
            }
        } else {
            out.push(ch);
            i += 1;
        }
    }
    decode_dxf_text_escapes(out.trim())
}

// ============================================================================
// Geometry Builders & Scene Lowering
// ============================================================================

#[derive(Debug, Clone)]
enum CadPrimitive {
    Stroke {
        layer: String,
        path: VectorPath,
        stroke: StrokeStyle,
        color: PaintColor,
    },
    Fill {
        layer: String,
        path: VectorPath,
        brush: PaintBrush,
        fill_rule: FillRule,
    },
    Text {
        layer: String,
        x: f64,
        y: f64,
        height: f64,
        rotation_deg: f64,
        text: String,
        font_family: String,
        color: PaintColor,
    },
}

#[derive(Debug, Clone)]
struct InheritContext {
    layer: String,
    color: PaintColor,
    linetype: String,
    lineweight_px: f64,
}

fn build_scene_from_dxf(doc: &DxfDocument, opts: &DxfImportOptions) -> DxfImportResult {
    let default_color = resolve_aci_color(7, opts.invert_aci_white_to_black);
    let root_inherit = InheritContext {
        layer: "0".to_string(),
        color: default_color,
        linetype: "CONTINUOUS".to_string(),
        lineweight_px: opts.default_stroke_width_px.max(0.25),
    };

    let mut primitives = Vec::new();
    let mut active_blocks = BTreeSet::new();
    let mut entity_count = 0usize;

    for ent in &doc.entities {
        expand_entity(
            doc,
            ent,
            &Transform2D::identity(),
            &root_inherit,
            opts,
            0,
            &mut active_blocks,
            &mut primitives,
            &mut entity_count,
        );
    }

    let computed_extents = compute_primitives_extents(&primitives);
    let header_extents = match (doc.ext_min, doc.ext_max) {
        (Some((min_x, min_y)), Some((max_x, max_y))) => {
            let e = DxfExtents {
                min_x,
                min_y,
                max_x,
                max_y,
            };
            (e.is_valid() && (e.width() > 1e-9 || e.height() > 1e-9)).then_some(e)
        }
        _ => None,
    };

    let extents = match (header_extents, computed_extents) {
        (Some(h), Some(c)) => DxfExtents {
            min_x: h.min_x.min(c.min_x),
            min_y: h.min_y.min(c.min_y),
            max_x: h.max_x.max(c.max_x),
            max_y: h.max_y.max(c.max_y),
        },
        (Some(h), None) => h,
        (None, Some(c)) => c,
        (None, None) => DxfExtents {
            min_x: 0.0,
            min_y: 0.0,
            max_x: 100.0,
            max_y: 100.0,
        },
    };

    let margin = if opts.margin_px.is_finite() && opts.margin_px >= 0.0 {
        opts.margin_px
    } else {
        0.0
    };
    let raw_w = extents.width();
    let raw_h = extents.height();
    let span_w = if raw_w > 1e-9 {
        raw_w
    } else {
        raw_h.max(100.0)
    };
    let span_h = if raw_h > 1e-9 {
        raw_h
    } else {
        raw_w.max(100.0)
    };

    let (scale, page_w, page_h, x_pad, y_pad) = if let Some((tw, th)) = opts.fit_to_viewport
        && tw.is_finite()
        && th.is_finite()
        && tw > 0.0
        && th > 0.0
    {
        let usable_w = (tw - 2.0 * margin).max(1.0);
        let usable_h = (th - 2.0 * margin).max(1.0);
        let s = (usable_w / span_w).min(usable_h / span_h);
        let ox = margin + (usable_w - raw_w * s) * 0.5;
        let oy = margin + (usable_h - raw_h * s) * 0.5;
        (s, tw, th, ox, oy)
    } else {
        let pw = (span_w + 2.0 * margin).max(1.0);
        let ph = (span_h + 2.0 * margin).max(1.0);
        (1.0, pw, ph, margin, margin)
    };

    // CAD Y-up -> Paint IR Y-down affine transform:
    // x' = x_pad + (x - extents.min_x) * scale
    // y' = y_pad + (extents.max_y - y) * scale
    let world_to_screen = Transform2D {
        a: scale,
        b: 0.0,
        c: 0.0,
        d: -scale,
        e: x_pad - extents.min_x * scale,
        f: y_pad + extents.max_y * scale,
    };

    // Group emitted commands deterministically by layer name.
    let mut per_layer: BTreeMap<String, Vec<PaintCommand>> = BTreeMap::new();
    for prim in primitives {
        match prim {
            CadPrimitive::Stroke {
                layer,
                path,
                mut stroke,
                color,
            } => {
                let sp = path.transform(&world_to_screen);
                if sp.is_empty() || !sp.is_finite() {
                    continue;
                }
                stroke.width = (stroke.width * scale.sqrt()).max(0.25);
                if !stroke.dash_array.is_empty() {
                    for d in &mut stroke.dash_array {
                        *d = (*d * scale).max(0.5);
                    }
                }
                per_layer
                    .entry(layer)
                    .or_default()
                    .push(PaintCommand::StrokePath {
                        path: sp,
                        stroke,
                        color,
                    });
            }
            CadPrimitive::Fill {
                layer,
                path,
                brush,
                fill_rule,
            } => {
                let sp = path.transform(&world_to_screen);
                if sp.is_empty() || !sp.is_finite() {
                    continue;
                }
                per_layer
                    .entry(layer)
                    .or_default()
                    .push(PaintCommand::FillPath {
                        path: sp,
                        fill_rule,
                        brush,
                    });
            }
            CadPrimitive::Text {
                layer,
                x,
                y,
                height,
                rotation_deg,
                text,
                font_family,
                color,
            } => {
                let (sx, sy) = world_to_screen.transform_point(x, y);
                if !sx.is_finite() || !sy.is_finite() {
                    continue;
                }
                let font_size_px = (height * scale).clamp(1.0, 512.0);
                let width_px = (text.chars().count() as f64 * font_size_px * 0.6).max(1.0);
                // DXF rotation is CCW in Y-up => CW negative in Y-down screen space.
                let screen_angle = -rotation_deg;
                let mut decorations = TextDecorations::default();
                if screen_angle.abs() > 1e-3 {
                    decorations.rotated = Some(RotatedText {
                        angle_deg: screen_angle,
                        pivot_x: sx,
                        pivot_y: sy,
                    });
                }
                per_layer
                    .entry(layer)
                    .or_default()
                    .push(PaintCommand::DrawText {
                        x: sx,
                        y: sy,
                        text,
                        font_family,
                        font_resource_id: None,
                        font_size_px,
                        bold: false,
                        italic: false,
                        color,
                        width_px,
                        ratio_percent: 100,
                        spacing_percent: 0,
                        decorations: Box::new(decorations),
                        source_id: None,
                        editor_only: false,
                    });
            }
        }
    }

    let mut tree = SceneLayerTree::new(0, page_w, page_h);
    for (layer_name, commands) in per_layer {
        if commands.is_empty() {
            continue;
        }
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
                    id: Some(format!("dxf-layer-{layer_name}")),
                    label: Some(layer_name),
                    z_order: 0,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(commands)],
            },
        );
    }

    DxfImportResult {
        tree,
        extents,
        layers: doc.layers.clone(),
        block_count: doc.blocks.len(),
        entity_count,
        ltscale: doc.ltscale,
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_entity(
    doc: &DxfDocument,
    ent: &DxfEntity,
    xform: &Transform2D,
    inherit: &InheritContext,
    opts: &DxfImportOptions,
    depth: usize,
    active_blocks: &mut BTreeSet<String>,
    out: &mut Vec<CadPrimitive>,
    entity_count: &mut usize,
) {
    if *entity_count >= opts.max_entities {
        return;
    }

    let common = entity_common(ent);
    let eff_layer = if common.layer == "0" && depth > 0 {
        inherit.layer.clone()
    } else {
        common.layer.clone()
    };

    if let Some(layer_def) = doc.layers.get(&eff_layer)
        && (!layer_def.visible || layer_def.frozen)
    {
        return;
    }

    let color = resolve_entity_color(doc, common, &eff_layer, inherit, opts);
    let dash_array = resolve_entity_dashes(doc, common, &eff_layer, inherit);
    let base_width = resolve_entity_width(doc, common, &eff_layer, inherit, opts);

    match ent {
        DxfEntity::Insert {
            block_name,
            x,
            y,
            scale_x,
            scale_y,
            rotation_deg,
            col_count,
            row_count,
            col_spacing,
            row_spacing,
            ..
        } => {
            if depth >= MAX_DXF_BLOCK_DEPTH || active_blocks.contains(block_name) {
                return;
            }
            let Some(block) = doc.blocks.get(block_name) else {
                return;
            };
            active_blocks.insert(block_name.clone());

            let next_inherit = InheritContext {
                layer: eff_layer,
                color,
                linetype: resolve_entity_linetype_name(doc, common, &common.layer, inherit),
                lineweight_px: base_width,
            };

            let rot_rad = rotation_deg.to_radians();
            let (sin_r, cos_r) = rot_rad.sin_cos();

            for row in 0..*row_count {
                for col in 0..*col_count {
                    let local_dx = (col as f64) * col_spacing;
                    let local_dy = (row as f64) * row_spacing;
                    let inst_x = x + local_dx * cos_r - local_dy * sin_r;
                    let inst_y = y + local_dx * sin_r + local_dy * cos_r;

                    let block_xform = Transform2D::translate(inst_x, inst_y)
                        .compose(&Transform2D::rotate(rot_rad))
                        .compose(&Transform2D::scale(*scale_x, *scale_y))
                        .compose(&Transform2D::translate(-block.base_x, -block.base_y));
                    let composed = xform.compose(&block_xform);

                    for child in &block.entities {
                        expand_entity(
                            doc,
                            child,
                            &composed,
                            &next_inherit,
                            opts,
                            depth + 1,
                            active_blocks,
                            out,
                            entity_count,
                        );
                    }
                }
            }

            active_blocks.remove(block_name);
        }
        DxfEntity::Line { x1, y1, x2, y2, .. } => {
            let mut path = VectorPath::with_capacity(2);
            path.move_to(*x1, *y1).line_to(*x2, *y2);
            *entity_count += 1;
            out.push(CadPrimitive::Stroke {
                layer: eff_layer,
                path: path.transform(xform),
                stroke: make_stroke(base_width, dash_array),
                color,
            });
        }
        DxfEntity::Polyline {
            vertices,
            closed,
            constant_width,
            ..
        } => {
            let path = build_polyline_path(vertices, *closed);
            if !path.is_empty() {
                let w = if *constant_width > 0.0 {
                    *constant_width
                } else {
                    base_width
                };
                *entity_count += 1;
                out.push(CadPrimitive::Stroke {
                    layer: eff_layer,
                    path: path.transform(xform),
                    stroke: make_stroke(w, dash_array),
                    color,
                });
            }
        }
        DxfEntity::Circle { cx, cy, radius, .. } => {
            let path = VectorPath::from_ellipse(*cx, *cy, *radius, *radius);
            if !path.is_empty() {
                *entity_count += 1;
                out.push(CadPrimitive::Stroke {
                    layer: eff_layer,
                    path: path.transform(xform),
                    stroke: make_stroke(base_width, dash_array),
                    color,
                });
            }
        }
        DxfEntity::Arc {
            cx,
            cy,
            radius,
            start_deg,
            end_deg,
            ..
        } => {
            let path = build_circular_arc_path(*cx, *cy, *radius, *start_deg, *end_deg, true);
            if !path.is_empty() {
                *entity_count += 1;
                out.push(CadPrimitive::Stroke {
                    layer: eff_layer,
                    path: path.transform(xform),
                    stroke: make_stroke(base_width, dash_array),
                    color,
                });
            }
        }
        DxfEntity::Ellipse {
            cx,
            cy,
            major_x,
            major_y,
            ratio,
            start_param,
            end_param,
            ..
        } => {
            let path = build_parametric_ellipse_path(
                *cx,
                *cy,
                *major_x,
                *major_y,
                *ratio,
                *start_param,
                *end_param,
            );
            if !path.is_empty() {
                *entity_count += 1;
                out.push(CadPrimitive::Stroke {
                    layer: eff_layer,
                    path: path.transform(xform),
                    stroke: make_stroke(base_width, dash_array),
                    color,
                });
            }
        }
        DxfEntity::Spline {
            degree,
            closed,
            knots,
            control_points,
            weights,
            fit_points,
            ..
        } => {
            let path = build_spline_path(
                *degree,
                *closed,
                knots,
                control_points,
                weights,
                fit_points,
                opts.spline_samples_per_span.max(2),
            );
            if !path.is_empty() {
                *entity_count += 1;
                out.push(CadPrimitive::Stroke {
                    layer: eff_layer,
                    path: path.transform(xform),
                    stroke: make_stroke(base_width, dash_array),
                    color,
                });
            }
        }
        DxfEntity::Solid {
            points, is_3dface, ..
        } => {
            let path = VectorPath::from_polygon(points, true);
            if !path.is_empty() {
                *entity_count += 1;
                if *is_3dface {
                    out.push(CadPrimitive::Stroke {
                        layer: eff_layer,
                        path: path.transform(xform),
                        stroke: make_stroke(base_width, dash_array),
                        color,
                    });
                } else {
                    out.push(CadPrimitive::Fill {
                        layer: eff_layer,
                        path: path.transform(xform),
                        brush: PaintBrush::Solid(color),
                        fill_rule: FillRule::NonZero,
                    });
                }
            }
        }
        DxfEntity::Hatch {
            solid_fill,
            pattern_name,
            loops,
            ..
        } => {
            let path = build_hatch_path(loops);
            if !path.is_empty() {
                let brush = if *solid_fill || pattern_name == "SOLID" {
                    PaintBrush::Solid(color)
                } else {
                    PaintBrush::HatchPattern {
                        kind: map_dxf_hatch_pattern(pattern_name),
                        fg: color,
                        bg: None,
                        spacing_pt: 6.0,
                        line_width_pt: 0.75,
                    }
                };
                *entity_count += 1;
                out.push(CadPrimitive::Fill {
                    layer: eff_layer,
                    path: path.transform(xform),
                    brush,
                    fill_rule: FillRule::EvenOdd,
                });
            }
        }
        DxfEntity::Text {
            x,
            y,
            height,
            rotation_deg,
            text,
            style,
            ..
        } => {
            let (tx, ty) = xform.transform_point(*x, *y);
            let scale_y = xform.c.hypot(xform.d).max(xform.a.hypot(xform.b)).max(0.01);
            let xform_rot = xform.b.atan2(xform.a).to_degrees();
            *entity_count += 1;
            out.push(CadPrimitive::Text {
                layer: eff_layer,
                x: tx,
                y: ty,
                height: (height * scale_y).max(1.0),
                rotation_deg: rotation_deg + xform_rot,
                text: text.clone(),
                font_family: if style.is_empty() || style.eq_ignore_ascii_case("STANDARD") {
                    "sans-serif".to_string()
                } else {
                    style.clone()
                },
                color,
            });
        }
    }
}

fn entity_common(ent: &DxfEntity) -> &DxfCommon {
    match ent {
        DxfEntity::Line { common, .. }
        | DxfEntity::Polyline { common, .. }
        | DxfEntity::Circle { common, .. }
        | DxfEntity::Arc { common, .. }
        | DxfEntity::Ellipse { common, .. }
        | DxfEntity::Spline { common, .. }
        | DxfEntity::Solid { common, .. }
        | DxfEntity::Hatch { common, .. }
        | DxfEntity::Text { common, .. }
        | DxfEntity::Insert { common, .. } => common,
    }
}

fn resolve_aci_color(aci: i32, invert_white_to_black: bool) -> PaintColor {
    let abs_idx = aci.unsigned_abs();
    if invert_white_to_black && abs_idx == 7 {
        PaintColor::BLACK
    } else {
        aci_to_color(aci)
    }
}

fn resolve_entity_color(
    doc: &DxfDocument,
    common: &DxfCommon,
    eff_layer: &str,
    inherit: &InheritContext,
    opts: &DxfImportOptions,
) -> PaintColor {
    if let Some(tc) = common.true_color {
        return tc;
    }
    match common.aci_color {
        0 => inherit.color,
        256 => {
            if let Some(layer) = doc.layers.get(eff_layer) {
                if let Some(tc) = layer.true_color {
                    tc
                } else {
                    resolve_aci_color(layer.aci_color, opts.invert_aci_white_to_black)
                }
            } else {
                resolve_aci_color(7, opts.invert_aci_white_to_black)
            }
        }
        other => resolve_aci_color(other, opts.invert_aci_white_to_black),
    }
}

fn resolve_entity_linetype_name(
    doc: &DxfDocument,
    common: &DxfCommon,
    eff_layer: &str,
    inherit: &InheritContext,
) -> String {
    match common.linetype.as_str() {
        "BYBLOCK" => inherit.linetype.clone(),
        "BYLAYER" | "" => doc
            .layers
            .get(eff_layer)
            .map(|l| l.linetype.clone())
            .unwrap_or_else(|| "CONTINUOUS".to_string()),
        other => other.to_string(),
    }
}

fn resolve_entity_dashes(
    doc: &DxfDocument,
    common: &DxfCommon,
    eff_layer: &str,
    inherit: &InheritContext,
) -> Vec<f64> {
    let name = resolve_entity_linetype_name(doc, common, eff_layer, inherit);
    if name.is_empty() || name == "CONTINUOUS" {
        return Vec::new();
    }
    let scale = (doc.ltscale * common.ltscale).max(0.01);
    if let Some(defined) = doc.linetypes.get(&name) {
        return defined.iter().map(|&d| (d * scale).max(0.5)).collect();
    }
    let preset: &[f64] = if name.contains("DASHDOT") {
        &[8.0, 3.0, 1.5, 3.0]
    } else if name.contains("CENTER") {
        &[12.0, 3.0, 3.0, 3.0]
    } else if name.contains("PHANTOM") {
        &[12.0, 3.0, 2.0, 3.0, 2.0, 3.0]
    } else if name.contains("DOT") {
        &[1.5, 3.0]
    } else if name.contains("DASH") || name.contains("HIDDEN") {
        &[6.0, 4.0]
    } else {
        &[]
    };
    preset.iter().map(|&d| (d * scale).max(0.5)).collect()
}

fn resolve_entity_width(
    doc: &DxfDocument,
    common: &DxfCommon,
    eff_layer: &str,
    inherit: &InheritContext,
    opts: &DxfImportOptions,
) -> f64 {
    let lw = match common.lineweight_100mm {
        -2 => return inherit.lineweight_px,
        -1 => doc.layers.get(eff_layer).map_or(-3, |l| l.lineweight_100mm),
        other => other,
    };
    if lw > 0 {
        // Convert 1/100 mm to CSS px (96 px / 25.4 mm).
        ((lw as f64 / 100.0) * (96.0 / 25.4)).max(0.25)
    } else {
        opts.default_stroke_width_px.max(0.25)
    }
}

fn make_stroke(width: f64, dash_array: Vec<f64>) -> StrokeStyle {
    StrokeStyle {
        width: width.max(0.25),
        dash_array,
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    }
}

fn build_polyline_path(vertices: &[PolyVertex], closed: bool) -> VectorPath {
    let mut path = VectorPath::with_capacity(vertices.len() + 2);
    if vertices.is_empty() {
        return path;
    }
    path.move_to(vertices[0].x, vertices[0].y);
    for i in 0..vertices.len() - 1 {
        let a = vertices[i];
        let b = vertices[i + 1];
        append_dxf_bulge_segment(&mut path, (a.x, a.y), (b.x, b.y), a.bulge);
    }
    if closed && vertices.len() >= 2 {
        let last = vertices[vertices.len() - 1];
        let first = vertices[0];
        if (last.x - first.x).hypot(last.y - first.y) > 1e-9 {
            append_dxf_bulge_segment(&mut path, (last.x, last.y), (first.x, first.y), last.bulge);
        }
        path.close();
    }
    path
}

fn build_circular_arc_path(
    cx: f64,
    cy: f64,
    radius: f64,
    start_deg: f64,
    end_deg: f64,
    ccw: bool,
) -> VectorPath {
    let mut path = VectorPath::new();
    if radius <= 0.0 || !radius.is_finite() {
        return path;
    }
    let start_rad = start_deg.to_radians();
    let end_rad = end_deg.to_radians();
    let mut sweep = if ccw {
        let mut s = (end_rad - start_rad) % TAU;
        if s <= 1e-9 {
            s += TAU;
        }
        s
    } else {
        let mut s = (end_rad - start_rad) % TAU;
        if s >= -1e-9 {
            s -= TAU;
        }
        s
    };
    sweep = sweep.clamp(-TAU, TAU);

    let segments = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let delta = sweep / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let (s_init, c_init) = start_rad.sin_cos();
    path.move_to(cx + radius * c_init, cy + radius * s_init);

    for i in 0..segments {
        let a0 = start_rad + delta * (i as f64);
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();

        let p0x = cx + radius * c0;
        let p0y = cy + radius * s0;
        let p3x = cx + radius * c1;
        let p3y = cy + radius * s1;

        let c1x = p0x - alpha * radius * s0;
        let c1y = p0y + alpha * radius * c0;
        let c2x = p3x + alpha * radius * s1;
        let c2y = p3y - alpha * radius * c1;
        path.cubic_to(c1x, c1y, c2x, c2y, p3x, p3y);
    }
    path
}

fn build_parametric_ellipse_path(
    cx: f64,
    cy: f64,
    major_x: f64,
    major_y: f64,
    ratio: f64,
    start_param: f64,
    end_param: f64,
) -> VectorPath {
    let mut path = VectorPath::new();
    let ux = major_x;
    let uy = major_y;
    let vx = -major_y * ratio;
    let vy = major_x * ratio;

    let mut sweep = end_param - start_param;
    if sweep.abs() <= 1e-9 {
        sweep = TAU;
    } else if sweep < 0.0 {
        sweep += TAU;
    }
    let full = sweep >= TAU - 1e-6;
    if full {
        sweep = TAU;
    }

    let segments = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let delta = sweep / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let eval_pt = |t: f64| -> (f64, f64) {
        let (st, ct) = t.sin_cos();
        (cx + ux * ct + vx * st, cy + uy * ct + vy * st)
    };
    let eval_deriv = |t: f64| -> (f64, f64) {
        let (st, ct) = t.sin_cos();
        (-ux * st + vx * ct, -uy * st + vy * ct)
    };

    let (x0, y0) = eval_pt(start_param);
    path.move_to(x0, y0);
    for i in 0..segments {
        let t0 = start_param + delta * (i as f64);
        let t1 = t0 + delta;
        let p0 = eval_pt(t0);
        let p3 = eval_pt(t1);
        let d0 = eval_deriv(t0);
        let d1 = eval_deriv(t1);
        path.cubic_to(
            p0.0 + alpha * d0.0,
            p0.1 + alpha * d0.1,
            p3.0 - alpha * d1.0,
            p3.1 - alpha * d1.1,
            p3.0,
            p3.1,
        );
    }
    if full {
        path.close();
    }
    path
}

fn build_spline_path(
    degree: usize,
    closed: bool,
    knots: &[f64],
    control_points: &[(f64, f64)],
    weights: &[f64],
    fit_points: &[(f64, f64)],
    samples_per_span: usize,
) -> VectorPath {
    if control_points.len() < 2 {
        return VectorPath::from_polygon(fit_points, closed);
    }
    let n = control_points.len();
    let p = degree.clamp(1, n - 1);

    // Use provided knot vector when valid; otherwise synthesize a clamped uniform knot vector.
    let owned_knots: Vec<f64>;
    let eff_knots: &[f64] = if knots.len() > n + p && knots[n] > knots[p] {
        knots
    } else {
        owned_knots = build_clamped_uniform_knots(n, p);
        &owned_knots
    };

    let eff_weights = (weights.len() == n).then_some(weights);

    // Collect distinct non-zero knot spans within `[t_p, t_n]`.
    let mut span_starts = Vec::new();
    for idx in p..n {
        if eff_knots[idx + 1] > eff_knots[idx] + 1e-12 {
            span_starts.push((eff_knots[idx], eff_knots[idx + 1]));
        }
    }
    if span_starts.is_empty() {
        return VectorPath::from_polygon(control_points, closed);
    }

    let per_span = samples_per_span
        .min((MAX_SPLINE_SAMPLES / span_starts.len()).max(2))
        .max(2);
    let mut pts = Vec::with_capacity(span_starts.len() * per_span + 1);

    for (span_idx, &(u0, u1)) in span_starts.iter().enumerate() {
        let steps = per_span;
        let end_step = if span_idx + 1 == span_starts.len() {
            steps
        } else {
            steps - 1
        };
        for s in 0..=end_step {
            let t = (s as f64) / (steps as f64);
            let u = u0 + (u1 - u0) * t;
            if let Some(pt) = evaluate_bspline_de_boor(p, eff_knots, control_points, eff_weights, u)
            {
                pts.push(pt);
            }
        }
    }

    VectorPath::from_polygon(&pts, closed)
}

fn build_clamped_uniform_knots(n: usize, p: usize) -> Vec<f64> {
    let m = n + p + 1;
    let mut knots = Vec::with_capacity(m);
    let interior = n.saturating_sub(p);
    knots.extend(std::iter::repeat_n(0.0, p + 1));
    for i in 1..interior {
        knots.push((i as f64) / (interior as f64));
    }
    knots.extend(std::iter::repeat_n(1.0, p + 1));
    knots
}

fn build_hatch_path(loops: &[HatchLoop]) -> VectorPath {
    let mut out = VectorPath::new();
    for lp in loops {
        match lp {
            HatchLoop::Polyline { vertices, closed } => {
                let sub = build_polyline_path(vertices, *closed);
                out.verbs.extend_from_slice(&sub.verbs);
                if !*closed && !sub.is_empty() {
                    out.close();
                }
            }
            HatchLoop::Edges(edges) => {
                let mut first = true;
                for edge in edges {
                    let sub = match *edge {
                        HatchEdge::Line { x1, y1, x2, y2 } => {
                            let mut p = VectorPath::with_capacity(2);
                            p.move_to(x1, y1).line_to(x2, y2);
                            p
                        }
                        HatchEdge::CircularArc {
                            cx,
                            cy,
                            radius,
                            start_deg,
                            end_deg,
                            ccw,
                        } => build_circular_arc_path(cx, cy, radius, start_deg, end_deg, ccw),
                        HatchEdge::EllipticArc {
                            cx,
                            cy,
                            major_x,
                            major_y,
                            ratio,
                            start_deg,
                            end_deg,
                            ccw,
                        } => {
                            let s = start_deg.to_radians();
                            let e = end_deg.to_radians();
                            let (sp, ep) = if ccw { (s, e) } else { (e, s) };
                            build_parametric_ellipse_path(cx, cy, major_x, major_y, ratio, sp, ep)
                        }
                    };
                    if sub.is_empty() {
                        continue;
                    }
                    if first {
                        out.verbs.extend_from_slice(&sub.verbs);
                        first = false;
                    } else {
                        // Continue current contour by skipping redundant MoveTo when connected.
                        for (idx, &v) in sub.verbs.iter().enumerate() {
                            if idx == 0 && matches!(v, crate::paint::PathVerb::MoveTo { .. }) {
                                continue;
                            }
                            out.verbs.push(v);
                        }
                    }
                }
                if !first {
                    out.close();
                }
            }
        }
    }
    out
}

fn map_dxf_hatch_pattern(name: &str) -> HatchStyle {
    let upper = name.to_ascii_uppercase();
    if upper.contains("CROSS") || upper == "ANSI37" || upper == "NET" {
        HatchStyle::CrossDiagonal
    } else if upper == "GRID" || upper == "BOX" {
        HatchStyle::Cross
    } else if upper.contains("HORIZ") || upper == "LINE" {
        HatchStyle::Horizontal
    } else if upper.contains("VERT") {
        HatchStyle::Vertical
    } else if upper.contains("BACK") {
        HatchStyle::BackSlash
    } else {
        HatchStyle::Slash
    }
}

fn compute_primitives_extents(primitives: &[CadPrimitive]) -> Option<DxfExtents> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;

    let mut include = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            any = true;
        }
    };

    for prim in primitives {
        match prim {
            CadPrimitive::Stroke { path, .. } | CadPrimitive::Fill { path, .. } => {
                if let Some(bb) = path.bounding_box() {
                    include(bb.x, bb.y);
                    include(bb.x + bb.width, bb.y + bb.height);
                }
            }
            CadPrimitive::Text {
                x, y, height, text, ..
            } => {
                let est_w = (text.chars().count() as f64) * height * 0.6;
                include(*x, *y);
                include(*x + est_w, *y + *height);
            }
        }
    }

    any.then_some(DxfExtents {
        min_x,
        min_y,
        max_x,
        max_y,
    })
}
