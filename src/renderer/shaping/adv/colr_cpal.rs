//! Pure-Rust OpenType Color Font parser (`CPAL` v0/v1 + `COLR` v0 & v1 Paint DAG)
//! emitting hierarchical [`crate::paint::SceneLayerTree`] graphs.
//!
//! Supported features:
//! - `CPAL` v0 and v1 palettes (BGRA -> `PaintColor`, palette type flags, foreground sentinel `0xFFFF`)
//! - `COLR` v0 base-glyph layer lists (`BaseGlyphRecord` + `LayerRecord`)
//! - `COLR` v1 Paint DAG:
//!   - `PaintColrLayers` (Format 1)
//!   - `PaintSolid` / `PaintVarSolid` (Formats 2–3)
//!   - `PaintLinearGradient` / `PaintVarLinearGradient` (Formats 4–5)
//!   - `PaintRadialGradient` / `PaintVarRadialGradient` (Formats 6–7)
//!   - `PaintSweepGradient` / `PaintVarSweepGradient` (Formats 8–9)
//!   - `PaintGlyph` (Format 10)
//!   - `PaintColrGlyph` (Format 11)
//!   - `PaintTransform` / `PaintVarTransform` (Formats 12–13)
//!   - `PaintTranslate` / `PaintScale*` / `PaintRotate*` / `PaintSkew*` (Formats 14–31)
//!   - `PaintComposite` (Format 32)
//!   - `ClipList` / `ClipBox` clipping
//! - Strict active-path cycle guard + maximum recursion depth guard (`MAX_COLR_DEPTH = 64`)

use super::{
    extract_sfnt_tables, read_f2dot14, read_fixed_16_16, read_i16, read_u8, read_u16, read_u24,
    read_u32,
};
use crate::paint::{
    BlendMode, ClipShape, FillRule, GradientStop, GroupMetadata, LayerNode, PaintBrush, PaintColor,
    PaintCommand, PaintPlane, SceneLayerTree, SemanticRole, SpreadMode, Transform2D, VectorPath,
};
use crate::units::RectPx;
use std::f64::consts::PI;

/// OpenType `CPAL` special palette index meaning "use the active text foreground color".
pub const PALETTE_INDEX_FOREGROUND: u16 = 0xFFFF;

/// Maximum COLR v1 DAG nesting depth permitted before rejecting with [`ColrError::MaxDepthExceeded`].
pub const MAX_COLR_DEPTH: usize = 64;

/// Maximum COLR layers expanded in a single glyph evaluation to bound memory/CPU on hostile fonts.
const MAX_COLR_NODES: usize = 2048;

// ============================================================================
// 1. `CPAL` — Color Palette Table (v0 & v1)
// ============================================================================

/// Palette usability flags from `CPAL` version 1 (`paletteTypesArray`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaletteFlags(pub u32);

impl PaletteFlags {
    pub const USABLE_WITH_LIGHT_BACKGROUND: u32 = 0x0001;
    pub const USABLE_WITH_DARK_BACKGROUND: u32 = 0x0002;

    #[inline]
    pub const fn usable_with_light_bg(self) -> bool {
        (self.0 & Self::USABLE_WITH_LIGHT_BACKGROUND) != 0
    }

    #[inline]
    pub const fn usable_with_dark_bg(self) -> bool {
        (self.0 & Self::USABLE_WITH_DARK_BACKGROUND) != 0
    }
}

/// Zero-copy OpenType `CPAL` table (v0 & v1).
#[derive(Debug, Clone, Copy)]
pub struct CpalTable<'a> {
    data: &'a [u8],
    version: u16,
    num_palette_entries: u16,
    num_palettes: u16,
    num_color_records: u16,
    color_records_off: usize,
    palette_types_off: Option<usize>,
    palette_labels_off: Option<usize>,
    palette_entry_labels_off: Option<usize>,
}

impl<'a> CpalTable<'a> {
    /// Parse an OpenType `CPAL` table (version 0 or 1).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 12 {
            return None;
        }
        let version = read_u16(data, 0)?;
        if version > 1 {
            return None;
        }
        let num_palette_entries = read_u16(data, 2)?;
        let num_palettes = read_u16(data, 4)?;
        let num_color_records = read_u16(data, 6)?;
        let color_records_off = read_u32(data, 8)? as usize;

        if num_palettes == 0 || num_palette_entries == 0 {
            return None;
        }
        let indices_end = 12usize.checked_add(usize::from(num_palettes).checked_mul(2)?)?;
        if indices_end > data.len() {
            return None;
        }
        let records_end =
            color_records_off.checked_add(usize::from(num_color_records).checked_mul(4)?)?;
        if records_end > data.len() {
            return None;
        }

        let (palette_types_off, palette_labels_off, palette_entry_labels_off) = if version == 1 {
            if indices_end.checked_add(12)? > data.len() {
                return None;
            }
            let t_off = read_u32(data, indices_end)? as usize;
            let l_off = read_u32(data, indices_end + 4)? as usize;
            let e_off = read_u32(data, indices_end + 8)? as usize;
            (
                (t_off != 0 && t_off < data.len()).then_some(t_off),
                (l_off != 0 && l_off < data.len()).then_some(l_off),
                (e_off != 0 && e_off < data.len()).then_some(e_off),
            )
        } else {
            (None, None, None)
        };

        Some(Self {
            data,
            version,
            num_palette_entries,
            num_palettes,
            num_color_records,
            color_records_off,
            palette_types_off,
            palette_labels_off,
            palette_entry_labels_off,
        })
    }

    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    #[inline]
    pub const fn num_palettes(&self) -> u16 {
        self.num_palettes
    }

    #[inline]
    pub const fn num_palette_entries(&self) -> u16 {
        self.num_palette_entries
    }

    /// Resolve `(palette_index, entry_index)` into an sRGB `PaintColor`, substituting `foreground`
    /// when `entry_index == 0xFFFF`.
    pub fn color(
        &self,
        palette_index: u16,
        entry_index: u16,
        foreground: PaintColor,
    ) -> Option<PaintColor> {
        if entry_index == PALETTE_INDEX_FOREGROUND {
            return Some(foreground);
        }
        if palette_index >= self.num_palettes || entry_index >= self.num_palette_entries {
            return None;
        }
        let first_rec = usize::from(read_u16(self.data, 12 + usize::from(palette_index) * 2)?);
        let rec_idx = first_rec.checked_add(usize::from(entry_index))?;
        if rec_idx >= usize::from(self.num_color_records) {
            return None;
        }
        let off = self.color_records_off + rec_idx * 4;
        // OpenType CPAL ColorRecord byte order is BGRA.
        let b = read_u8(self.data, off)?;
        let g = read_u8(self.data, off + 1)?;
        let r = read_u8(self.data, off + 2)?;
        let a = read_u8(self.data, off + 3)?;
        Some(PaintColor::rgba(r, g, b, a))
    }

    /// Return `CPAL` v1 palette usability flags for `palette_index`.
    pub fn palette_flags(&self, palette_index: u16) -> Option<PaletteFlags> {
        let base = self.palette_types_off?;
        if palette_index >= self.num_palettes {
            return None;
        }
        let raw = read_u32(self.data, base + usize::from(palette_index) * 4)?;
        Some(PaletteFlags(raw))
    }

    /// Return `CPAL` v1 palette label `name` table ID for `palette_index`.
    pub fn palette_label_name_id(&self, palette_index: u16) -> Option<u16> {
        let base = self.palette_labels_off?;
        if palette_index >= self.num_palettes {
            return None;
        }
        read_u16(self.data, base + usize::from(palette_index) * 2)
    }

    /// Return `CPAL` v1 palette entry label `name` table ID for `entry_index`.
    pub fn palette_entry_label_name_id(&self, entry_index: u16) -> Option<u16> {
        let base = self.palette_entry_labels_off?;
        if entry_index >= self.num_palette_entries {
            return None;
        }
        read_u16(self.data, base + usize::from(entry_index) * 2)
    }
}

// ============================================================================
// 2. `COLR` v0 & v1 Data Model & Error Types
// ============================================================================

/// Error returned while parsing or evaluating a `COLR` paint graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColrError {
    GlyphNotFound(u16),
    CycleDetected { offset: usize },
    MaxDepthExceeded,
    NodeBudgetExceeded,
    MalformedSubtable { offset: usize },
    UnsupportedPaintFormat(u8),
}

/// Single `COLR` v0 layer record (`glyph_id`, `palette_index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColrV0Layer {
    pub glyph_id: u16,
    pub palette_index: u16,
}

/// `COLR` v1 `ClipBox` in font design units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColrClipBox {
    pub x_min: f64,
    pub y_min: f64,
    pub x_max: f64,
    pub y_max: f64,
}

/// Single resolved color stop inside a `COLR` v1 `ColorLine`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColrColorStop {
    pub stop_offset: f64,
    pub palette_index: u16,
    pub alpha: f32,
}

/// Parsed `COLR` v1 `ColorLine` (`extend` spread mode + color stops).
#[derive(Debug, Clone, PartialEq)]
pub struct ColrColorLine {
    pub extend: SpreadMode,
    pub stops: Vec<ColrColorStop>,
}

/// OpenType `COLR` v1 `CompositeMode` enumeration (values `0..=27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColrCompositeMode {
    Clear,
    Src,
    Dest,
    SrcOver,
    DestOver,
    SrcIn,
    DestIn,
    SrcOut,
    DestOut,
    SrcAtop,
    DestAtop,
    Xor,
    Plus,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Multiply,
    HslHue,
    HslSaturation,
    HslColor,
    HslLuminosity,
}

impl ColrCompositeMode {
    pub fn from_u8(raw: u8) -> Option<Self> {
        Some(match raw {
            0 => Self::Clear,
            1 => Self::Src,
            2 => Self::Dest,
            3 => Self::SrcOver,
            4 => Self::DestOver,
            5 => Self::SrcIn,
            6 => Self::DestIn,
            7 => Self::SrcOut,
            8 => Self::DestOut,
            9 => Self::SrcAtop,
            10 => Self::DestAtop,
            11 => Self::Xor,
            12 => Self::Plus,
            13 => Self::Screen,
            14 => Self::Overlay,
            15 => Self::Darken,
            16 => Self::Lighten,
            17 => Self::ColorDodge,
            18 => Self::ColorBurn,
            19 => Self::HardLight,
            20 => Self::SoftLight,
            21 => Self::Difference,
            22 => Self::Exclusion,
            23 => Self::Multiply,
            24 => Self::HslHue,
            25 => Self::HslSaturation,
            26 => Self::HslColor,
            27 => Self::HslLuminosity,
            _ => return None,
        })
    }

    /// Map this `COLR` v1 composite mode onto the Paint IR [`BlendMode`].
    pub const fn to_paint_blend_mode(self) -> BlendMode {
        match self {
            Self::Multiply => BlendMode::Multiply,
            Self::Screen => BlendMode::Screen,
            Self::Overlay => BlendMode::Overlay,
            Self::Darken => BlendMode::Darken,
            Self::Lighten => BlendMode::Lighten,
            Self::ColorDodge => BlendMode::ColorDodge,
            Self::ColorBurn => BlendMode::ColorBurn,
            Self::HardLight => BlendMode::HardLight,
            Self::SoftLight => BlendMode::SoftLight,
            Self::Difference => BlendMode::Difference,
            Self::Exclusion => BlendMode::Exclusion,
            _ => BlendMode::Normal,
        }
    }
}

/// Decoded `COLR` v1 Paint DAG node (cycle-checked).
#[derive(Debug, Clone, PartialEq)]
pub enum ColrPaint {
    ColrLayers {
        layers: Vec<ColrPaint>,
    },
    Solid {
        palette_index: u16,
        alpha: f32,
    },
    LinearGradient {
        color_line: ColrColorLine,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    RadialGradient {
        color_line: ColrColorLine,
        x0: f64,
        y0: f64,
        radius0: f64,
        x1: f64,
        y1: f64,
        radius1: f64,
    },
    SweepGradient {
        color_line: ColrColorLine,
        center_x: f64,
        center_y: f64,
        /// Start angle in degrees (`F2DOT14` half-turns * 180).
        start_angle_deg: f64,
        /// End angle in degrees (`F2DOT14` half-turns * 180).
        end_angle_deg: f64,
    },
    Glyph {
        glyph_id: u16,
        paint: Box<ColrPaint>,
    },
    Transform {
        matrix: Transform2D,
        paint: Box<ColrPaint>,
    },
    Composite {
        mode: ColrCompositeMode,
        source: Box<ColrPaint>,
        backdrop: Box<ColrPaint>,
    },
}

/// Placement and palette options when rendering a `COLR` glyph into a [`SceneLayerTree`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColrRenderOptions {
    pub palette_index: u16,
    pub foreground: PaintColor,
    /// Target canvas width in pixels.
    pub canvas_width_px: f64,
    /// Target canvas height in pixels.
    pub canvas_height_px: f64,
    /// Glyph origin X in canvas pixel space.
    pub origin_x_px: f64,
    /// Glyph baseline Y in canvas pixel space.
    pub origin_y_px: f64,
    /// Design-units-to-pixels scale (`font_size_px / units_per_em`).
    pub scale: f64,
    /// Units per em (used for fallback clip/path bounds when an outline resolver returns `None`).
    pub units_per_em: f64,
}

impl Default for ColrRenderOptions {
    fn default() -> Self {
        Self {
            palette_index: 0,
            foreground: PaintColor::BLACK,
            canvas_width_px: 100.0,
            canvas_height_px: 100.0,
            origin_x_px: 0.0,
            origin_y_px: 80.0,
            scale: 0.1,
            units_per_em: 1000.0,
        }
    }
}

// ============================================================================
// 3. `COLR` Table Zero-Copy Parser & SceneLayerTree Emitter
// ============================================================================

/// Zero-copy OpenType `COLR` table supporting both v0 layer lists and v1 Paint DAGs.
#[derive(Debug, Clone, Copy)]
pub struct ColrTable<'a> {
    data: &'a [u8],
    version: u16,
    num_base_glyph_records: u16,
    base_glyph_records_off: usize,
    layer_records_off: usize,
    num_layer_records: u16,
    base_glyph_list_off: Option<usize>,
    layer_list_off: Option<usize>,
    clip_list_off: Option<usize>,
}

impl<'a> ColrTable<'a> {
    /// Parse an OpenType `COLR` table (version 0 or 1).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 14 {
            return None;
        }
        let version = read_u16(data, 0)?;
        if version > 1 {
            return None;
        }
        let num_base_glyph_records = read_u16(data, 2)?;
        let base_glyph_records_off = read_u32(data, 4)? as usize;
        let layer_records_off = read_u32(data, 8)? as usize;
        let num_layer_records = read_u16(data, 12)?;

        let (base_glyph_list_off, layer_list_off, clip_list_off) = if version == 1 {
            if data.len() < 34 {
                return None;
            }
            let bgl = read_u32(data, 14)? as usize;
            let ll = read_u32(data, 18)? as usize;
            let cl = read_u32(data, 22)? as usize;
            (
                (bgl != 0 && bgl < data.len()).then_some(bgl),
                (ll != 0 && ll < data.len()).then_some(ll),
                (cl != 0 && cl < data.len()).then_some(cl),
            )
        } else {
            (None, None, None)
        };

        Some(Self {
            data,
            version,
            num_base_glyph_records,
            base_glyph_records_off,
            layer_records_off,
            num_layer_records,
            base_glyph_list_off,
            layer_list_off,
            clip_list_off,
        })
    }

    /// Parse both `COLR` and `CPAL` tables directly from an SFNT font buffer.
    pub fn parse_sfnt(font_bytes: &'a [u8], face_index: u32) -> Option<(Self, CpalTable<'a>)> {
        let tables = extract_sfnt_tables(font_bytes, face_index)?;
        let colr = Self::parse(tables.get(b"COLR").copied()?)?;
        let cpal = CpalTable::parse(tables.get(b"CPAL").copied()?)?;
        Some((colr, cpal))
    }

    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Look up `COLR` v0 layers for `glyph_id` via binary search over `BaseGlyphRecord`s.
    pub fn v0_layers(&self, glyph_id: u16) -> Option<Vec<ColrV0Layer>> {
        let count = usize::from(self.num_base_glyph_records);
        if count == 0 {
            return None;
        }
        let records_end = self.base_glyph_records_off.checked_add(count * 6)?;
        if records_end > self.data.len() {
            return None;
        }

        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = self.base_glyph_records_off + mid * 6;
            let gid = read_u16(self.data, off)?;
            match gid.cmp(&glyph_id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let first_layer = usize::from(read_u16(self.data, off + 2)?);
                    let num_layers = usize::from(read_u16(self.data, off + 4)?);
                    let end_layer = first_layer.checked_add(num_layers)?;
                    if end_layer > usize::from(self.num_layer_records) {
                        return None;
                    }
                    let bytes_end = self.layer_records_off.checked_add(end_layer * 4)?;
                    if bytes_end > self.data.len() {
                        return None;
                    }
                    let mut out = Vec::with_capacity(num_layers);
                    for i in first_layer..end_layer {
                        let loff = self.layer_records_off + i * 4;
                        let lgid = read_u16(self.data, loff)?;
                        let pal = read_u16(self.data, loff + 2)?;
                        out.push(ColrV0Layer {
                            glyph_id: lgid,
                            palette_index: pal,
                        });
                    }
                    return Some(out);
                }
            }
        }
        None
    }

    /// Look up an optional `COLR` v1 `ClipBox` for `glyph_id`.
    pub fn v1_clip_box(&self, glyph_id: u16) -> Option<ColrClipBox> {
        let cl_off = self.clip_list_off?;
        let cl = self.data.get(cl_off..)?;
        if read_u8(cl, 0)? != 1 {
            return None;
        }
        let num_clips = read_u32(cl, 1)? as usize;
        let table_end = 5usize.checked_add(num_clips.checked_mul(7)?)?;
        if table_end > cl.len() {
            return None;
        }

        // Binary search on Clip records sorted by startGlyphID.
        let mut lo = 0usize;
        let mut hi = num_clips;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec_off = 5 + mid * 7;
            let start_gid = read_u16(cl, rec_off)?;
            let end_gid = read_u16(cl, rec_off + 2)?;
            if glyph_id < start_gid {
                hi = mid;
            } else if glyph_id > end_gid {
                lo = mid + 1;
            } else {
                let box_off = read_u24(cl, rec_off + 4)? as usize;
                let cb = cl.get(box_off..)?;
                let format = read_u8(cb, 0)?;
                if format != 1 && format != 2 {
                    return None;
                }
                let x_min = f64::from(read_i16(cb, 1)?);
                let y_min = f64::from(read_i16(cb, 3)?);
                let x_max = f64::from(read_i16(cb, 5)?);
                let y_max = f64::from(read_i16(cb, 7)?);
                return Some(ColrClipBox {
                    x_min,
                    y_min,
                    x_max,
                    y_max,
                });
            }
        }
        None
    }

    /// Look up and decode the `COLR` v1 Paint DAG for `glyph_id` with active-path cycle detection.
    pub fn v1_paint(&self, glyph_id: u16) -> Result<ColrPaint, ColrError> {
        let root_off = self
            .find_v1_base_glyph_paint_offset(glyph_id)
            .ok_or(ColrError::GlyphNotFound(glyph_id))?;
        let mut active_stack = Vec::with_capacity(16);
        let mut node_budget = MAX_COLR_NODES;
        self.decode_paint_at(root_off, &mut active_stack, &mut node_budget)
    }

    /// Render a color glyph (preferring `COLR` v1 when present, falling back to `COLR` v0)
    /// into a hierarchical [`SceneLayerTree`].
    ///
    /// `outline_resolver` returns the vector outline for a given glyph ID in font design units
    /// (Y-up font space). When it returns `None`, a clean bounding em-box fallback path is used.
    pub fn render_glyph_to_scene_tree<F>(
        &self,
        cpal: &CpalTable<'_>,
        glyph_id: u16,
        opts: &ColrRenderOptions,
        mut outline_resolver: F,
    ) -> Result<SceneLayerTree, ColrError>
    where
        F: FnMut(u16) -> Option<VectorPath>,
    {
        let mut tree = SceneLayerTree::new(0, opts.canvas_width_px, opts.canvas_height_px);
        // Map font design units (Y-up) into canvas pixel space (Y-down):
        // x' = origin_x + scale * x, y' = origin_y - scale * y
        let font_to_canvas = Transform2D {
            a: opts.scale,
            b: 0.0,
            c: 0.0,
            d: -opts.scale,
            e: opts.origin_x_px,
            f: opts.origin_y_px,
        };

        if self.version == 1
            && let Some(root_off) = self.find_v1_base_glyph_paint_offset(glyph_id)
        {
            let mut active_stack = Vec::with_capacity(16);
            let mut node_budget = MAX_COLR_NODES;
            let paint = self.decode_paint_at(root_off, &mut active_stack, &mut node_budget)?;
            let clip_box = self.v1_clip_box(glyph_id);
            let fallback_rect = clip_box_to_rect(clip_box, opts.units_per_em);
            let inner = lower_colr_paint_to_layer_node(
                &paint,
                cpal,
                opts.palette_index,
                opts.foreground,
                fallback_rect,
                &mut outline_resolver,
            );
            let clip_shape = clip_box.map(|cb| {
                ClipShape::Rect(RectPx {
                    x: cb.x_min.min(cb.x_max),
                    y: cb.y_min.min(cb.y_max),
                    width: (cb.x_max - cb.x_min).abs(),
                    height: (cb.y_max - cb.y_min).abs(),
                })
            });
            let root = LayerNode::Group {
                transform: Some(font_to_canvas),
                clip: clip_shape,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    label: Some(format!("colr-v1-gid-{glyph_id}")),
                    ..GroupMetadata::default()
                }),
                children: vec![inner],
            };
            tree.push_node(PaintPlane::FlowContent, root);
            return Ok(tree);
        }

        // Fall back to COLR v0 layer list
        let layers = self
            .v0_layers(glyph_id)
            .ok_or(ColrError::GlyphNotFound(glyph_id))?;
        let mut cmds = Vec::with_capacity(layers.len());
        for layer in layers {
            let color = cpal
                .color(opts.palette_index, layer.palette_index, opts.foreground)
                .unwrap_or(opts.foreground);
            let path = outline_resolver(layer.glyph_id)
                .unwrap_or_else(|| fallback_glyph_path(opts.units_per_em));
            cmds.push(PaintCommand::FillPath {
                path,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(color),
            });
        }
        let root = LayerNode::Group {
            transform: Some(font_to_canvas),
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Shape),
                label: Some(format!("colr-v0-gid-{glyph_id}")),
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(cmds)],
        };
        tree.push_node(PaintPlane::FlowContent, root);
        Ok(tree)
    }

    // --- Internal COLR v1 binary decoders ---

    fn find_v1_base_glyph_paint_offset(&self, glyph_id: u16) -> Option<usize> {
        let bgl_off = self.base_glyph_list_off?;
        let bgl = self.data.get(bgl_off..)?;
        let count = read_u32(bgl, 0)? as usize;
        let records_end = 4usize.checked_add(count.checked_mul(6)?)?;
        if records_end > bgl.len() {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec_off = 4 + mid * 6;
            let gid = read_u16(bgl, rec_off)?;
            match gid.cmp(&glyph_id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let rel_paint_off = read_u32(bgl, rec_off + 2)? as usize;
                    let abs_off = bgl_off.checked_add(rel_paint_off)?;
                    return (abs_off < self.data.len()).then_some(abs_off);
                }
            }
        }
        None
    }

    fn decode_paint_at(
        &self,
        offset: usize,
        active_stack: &mut Vec<usize>,
        node_budget: &mut usize,
    ) -> Result<ColrPaint, ColrError> {
        if active_stack.contains(&offset) {
            return Err(ColrError::CycleDetected { offset });
        }
        if active_stack.len() >= MAX_COLR_DEPTH {
            return Err(ColrError::MaxDepthExceeded);
        }
        if *node_budget == 0 {
            return Err(ColrError::NodeBudgetExceeded);
        }
        *node_budget -= 1;

        let sub = self
            .data
            .get(offset..)
            .ok_or(ColrError::MalformedSubtable { offset })?;
        let format = read_u8(sub, 0).ok_or(ColrError::MalformedSubtable { offset })?;

        active_stack.push(offset);
        let result = self.decode_paint_body(offset, sub, format, active_stack, node_budget);
        active_stack.pop();
        result
    }

    fn decode_paint_body(
        &self,
        offset: usize,
        sub: &[u8],
        format: u8,
        active_stack: &mut Vec<usize>,
        node_budget: &mut usize,
    ) -> Result<ColrPaint, ColrError> {
        let malformed = || ColrError::MalformedSubtable { offset };
        match format {
            // Format 1: PaintColrLayers
            1 => {
                let num_layers = usize::from(read_u8(sub, 1).ok_or_else(malformed)?);
                let first_layer = read_u32(sub, 2).ok_or_else(malformed)? as usize;
                let ll_off = self.layer_list_off.ok_or_else(malformed)?;
                let ll = self.data.get(ll_off..).ok_or_else(malformed)?;
                let total_layers = read_u32(ll, 0).ok_or_else(malformed)? as usize;
                let end_layer = first_layer.checked_add(num_layers).ok_or_else(malformed)?;
                if end_layer > total_layers {
                    return Err(malformed());
                }
                let mut layers = Vec::with_capacity(num_layers);
                for idx in first_layer..end_layer {
                    let entry_off = 4usize
                        .checked_add(idx.checked_mul(4).ok_or_else(malformed)?)
                        .ok_or_else(malformed)?;
                    let rel = read_u32(ll, entry_off).ok_or_else(malformed)? as usize;
                    let abs = ll_off.checked_add(rel).ok_or_else(malformed)?;
                    layers.push(self.decode_paint_at(abs, active_stack, node_budget)?);
                }
                Ok(ColrPaint::ColrLayers { layers })
            }
            // Format 2 / 3: PaintSolid / PaintVarSolid
            2 | 3 => {
                let palette_index = read_u16(sub, 1).ok_or_else(malformed)?;
                let alpha = read_f2dot14(sub, 3).ok_or_else(malformed)?.clamp(0.0, 1.0);
                Ok(ColrPaint::Solid {
                    palette_index,
                    alpha,
                })
            }
            // Format 4 / 5: PaintLinearGradient / PaintVarLinearGradient
            4 | 5 => {
                let cl_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let color_line =
                    self.decode_color_line(offset.checked_add(cl_rel).ok_or_else(malformed)?)?;
                let x0 = f64::from(read_i16(sub, 4).ok_or_else(malformed)?);
                let y0 = f64::from(read_i16(sub, 6).ok_or_else(malformed)?);
                let x1 = f64::from(read_i16(sub, 8).ok_or_else(malformed)?);
                let y1 = f64::from(read_i16(sub, 10).ok_or_else(malformed)?);
                let x2 = f64::from(read_i16(sub, 12).ok_or_else(malformed)?);
                let y2 = f64::from(read_i16(sub, 14).ok_or_else(malformed)?);
                Ok(ColrPaint::LinearGradient {
                    color_line,
                    x0,
                    y0,
                    x1,
                    y1,
                    x2,
                    y2,
                })
            }
            // Format 6 / 7: PaintRadialGradient / PaintVarRadialGradient
            6 | 7 => {
                let cl_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let color_line =
                    self.decode_color_line(offset.checked_add(cl_rel).ok_or_else(malformed)?)?;
                let x0 = f64::from(read_i16(sub, 4).ok_or_else(malformed)?);
                let y0 = f64::from(read_i16(sub, 6).ok_or_else(malformed)?);
                let radius0 = f64::from(read_u16(sub, 8).ok_or_else(malformed)?);
                let x1 = f64::from(read_i16(sub, 10).ok_or_else(malformed)?);
                let y1 = f64::from(read_i16(sub, 12).ok_or_else(malformed)?);
                let radius1 = f64::from(read_u16(sub, 14).ok_or_else(malformed)?);
                Ok(ColrPaint::RadialGradient {
                    color_line,
                    x0,
                    y0,
                    radius0,
                    x1,
                    y1,
                    radius1,
                })
            }
            // Format 8 / 9: PaintSweepGradient / PaintVarSweepGradient
            8 | 9 => {
                let cl_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let color_line =
                    self.decode_color_line(offset.checked_add(cl_rel).ok_or_else(malformed)?)?;
                let center_x = f64::from(read_i16(sub, 4).ok_or_else(malformed)?);
                let center_y = f64::from(read_i16(sub, 6).ok_or_else(malformed)?);
                let start_angle_deg =
                    f64::from(read_f2dot14(sub, 8).ok_or_else(malformed)?) * 180.0;
                let end_angle_deg = f64::from(read_f2dot14(sub, 10).ok_or_else(malformed)?) * 180.0;
                Ok(ColrPaint::SweepGradient {
                    color_line,
                    center_x,
                    center_y,
                    start_angle_deg,
                    end_angle_deg,
                })
            }
            // Format 10: PaintGlyph
            10 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let glyph_id = read_u16(sub, 4).ok_or_else(malformed)?;
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Glyph {
                    glyph_id,
                    paint: Box::new(paint),
                })
            }
            // Format 11: PaintColrGlyph (indirect reference to another BaseGlyphList entry)
            11 => {
                let glyph_id = read_u16(sub, 1).ok_or_else(malformed)?;
                let target_off = self
                    .find_v1_base_glyph_paint_offset(glyph_id)
                    .ok_or(ColrError::GlyphNotFound(glyph_id))?;
                self.decode_paint_at(target_off, active_stack, node_budget)
            }
            // Format 12 / 13: PaintTransform / PaintVarTransform
            12 | 13 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let xform_rel = read_u24(sub, 4).ok_or_else(malformed)? as usize;
                let xform_abs = offset.checked_add(xform_rel).ok_or_else(malformed)?;
                let matrix = self.decode_affine2x3(xform_abs)?;
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix,
                    paint: Box::new(paint),
                })
            }
            // Format 14 / 15: PaintTranslate / PaintVarTranslate
            14 | 15 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let dx = f64::from(read_i16(sub, 4).ok_or_else(malformed)?);
                let dy = f64::from(read_i16(sub, 6).ok_or_else(malformed)?);
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix: Transform2D::translate(dx, dy),
                    paint: Box::new(paint),
                })
            }
            // Format 16 / 17: PaintScale / PaintVarScale
            16 | 17 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let sx = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?);
                let sy = f64::from(read_f2dot14(sub, 6).ok_or_else(malformed)?);
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix: Transform2D::scale(sx, sy),
                    paint: Box::new(paint),
                })
            }
            // Format 18 / 19: PaintScaleAroundCenter
            18 | 19 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let sx = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?);
                let sy = f64::from(read_f2dot14(sub, 6).ok_or_else(malformed)?);
                let cx = f64::from(read_i16(sub, 8).ok_or_else(malformed)?);
                let cy = f64::from(read_i16(sub, 10).ok_or_else(malformed)?);
                let matrix = Transform2D::translate(cx, cy)
                    .compose(&Transform2D::scale(sx, sy))
                    .compose(&Transform2D::translate(-cx, -cy));
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix,
                    paint: Box::new(paint),
                })
            }
            // Format 20 / 21: PaintScaleUniform
            20 | 21 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let s = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?);
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix: Transform2D::scale(s, s),
                    paint: Box::new(paint),
                })
            }
            // Format 22 / 23: PaintScaleUniformAroundCenter
            22 | 23 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let s = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?);
                let cx = f64::from(read_i16(sub, 6).ok_or_else(malformed)?);
                let cy = f64::from(read_i16(sub, 8).ok_or_else(malformed)?);
                let matrix = Transform2D::translate(cx, cy)
                    .compose(&Transform2D::scale(s, s))
                    .compose(&Transform2D::translate(-cx, -cy));
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix,
                    paint: Box::new(paint),
                })
            }
            // Format 24 / 25: PaintRotate
            24 | 25 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let angle_rad = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?) * PI;
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix: Transform2D::rotate(angle_rad),
                    paint: Box::new(paint),
                })
            }
            // Format 26 / 27: PaintRotateAroundCenter
            26 | 27 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let angle_rad = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?) * PI;
                let cx = f64::from(read_i16(sub, 6).ok_or_else(malformed)?);
                let cy = f64::from(read_i16(sub, 8).ok_or_else(malformed)?);
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix: Transform2D::rotate_around(angle_rad, cx, cy),
                    paint: Box::new(paint),
                })
            }
            // Format 28 / 29: PaintSkew
            28 | 29 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let ax = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?) * PI;
                let ay = f64::from(read_f2dot14(sub, 6).ok_or_else(malformed)?) * PI;
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix: Transform2D::skew(-ax, ay),
                    paint: Box::new(paint),
                })
            }
            // Format 30 / 31: PaintSkewAroundCenter
            30 | 31 => {
                let child_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let ax = f64::from(read_f2dot14(sub, 4).ok_or_else(malformed)?) * PI;
                let ay = f64::from(read_f2dot14(sub, 6).ok_or_else(malformed)?) * PI;
                let cx = f64::from(read_i16(sub, 8).ok_or_else(malformed)?);
                let cy = f64::from(read_i16(sub, 10).ok_or_else(malformed)?);
                let matrix = Transform2D::translate(cx, cy)
                    .compose(&Transform2D::skew(-ax, ay))
                    .compose(&Transform2D::translate(-cx, -cy));
                let child_abs = offset.checked_add(child_rel).ok_or_else(malformed)?;
                let paint = self.decode_paint_at(child_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Transform {
                    matrix,
                    paint: Box::new(paint),
                })
            }
            // Format 32: PaintComposite
            32 => {
                let src_rel = read_u24(sub, 1).ok_or_else(malformed)? as usize;
                let mode_raw = read_u8(sub, 4).ok_or_else(malformed)?;
                let dst_rel = read_u24(sub, 5).ok_or_else(malformed)? as usize;
                let mode = ColrCompositeMode::from_u8(mode_raw).ok_or_else(malformed)?;
                let dst_abs = offset.checked_add(dst_rel).ok_or_else(malformed)?;
                let src_abs = offset.checked_add(src_rel).ok_or_else(malformed)?;
                let backdrop = self.decode_paint_at(dst_abs, active_stack, node_budget)?;
                let source = self.decode_paint_at(src_abs, active_stack, node_budget)?;
                Ok(ColrPaint::Composite {
                    mode,
                    source: Box::new(source),
                    backdrop: Box::new(backdrop),
                })
            }
            other => Err(ColrError::UnsupportedPaintFormat(other)),
        }
    }

    fn decode_color_line(&self, offset: usize) -> Result<ColrColorLine, ColrError> {
        let malformed = || ColrError::MalformedSubtable { offset };
        let cl = self.data.get(offset..).ok_or_else(malformed)?;
        let extend = match read_u8(cl, 0).ok_or_else(malformed)? {
            0 => SpreadMode::Pad,
            1 => SpreadMode::Repeat,
            2 => SpreadMode::Reflect,
            _ => SpreadMode::Pad,
        };
        let num_stops = usize::from(read_u16(cl, 1).ok_or_else(malformed)?);
        let needed = 3usize
            .checked_add(num_stops.checked_mul(6).ok_or_else(malformed)?)
            .ok_or_else(malformed)?;
        if needed > cl.len() {
            return Err(malformed());
        }
        let mut stops = Vec::with_capacity(num_stops);
        for i in 0..num_stops {
            let soff = 3 + i * 6;
            let stop_offset = f64::from(read_f2dot14(cl, soff).ok_or_else(malformed)?);
            let palette_index = read_u16(cl, soff + 2).ok_or_else(malformed)?;
            let alpha = read_f2dot14(cl, soff + 4)
                .ok_or_else(malformed)?
                .clamp(0.0, 1.0);
            stops.push(ColrColorStop {
                stop_offset,
                palette_index,
                alpha,
            });
        }
        Ok(ColrColorLine { extend, stops })
    }

    fn decode_affine2x3(&self, offset: usize) -> Result<Transform2D, ColrError> {
        let malformed = || ColrError::MalformedSubtable { offset };
        let sub = self.data.get(offset..).ok_or_else(malformed)?;
        let xx = read_fixed_16_16(sub, 0).ok_or_else(malformed)?;
        let yx = read_fixed_16_16(sub, 4).ok_or_else(malformed)?;
        let xy = read_fixed_16_16(sub, 8).ok_or_else(malformed)?;
        let yy = read_fixed_16_16(sub, 12).ok_or_else(malformed)?;
        let dx = read_fixed_16_16(sub, 16).ok_or_else(malformed)?;
        let dy = read_fixed_16_16(sub, 20).ok_or_else(malformed)?;
        Ok(Transform2D {
            a: xx,
            b: yx,
            c: xy,
            d: yy,
            e: dx,
            f: dy,
        })
    }
}

// ============================================================================
// 4. Lowering `ColrPaint` DAG -> `paint::LayerNode`
// ============================================================================

fn clip_box_to_rect(clip_box: Option<ColrClipBox>, units_per_em: f64) -> RectPx {
    match clip_box {
        Some(cb) => RectPx {
            x: cb.x_min.min(cb.x_max),
            y: cb.y_min.min(cb.y_max),
            width: (cb.x_max - cb.x_min).abs(),
            height: (cb.y_max - cb.y_min).abs(),
        },
        None => RectPx {
            x: 0.0,
            y: 0.0,
            width: units_per_em,
            height: units_per_em,
        },
    }
}

fn fallback_glyph_path(units_per_em: f64) -> VectorPath {
    VectorPath::from_rect(0.0, 0.0, units_per_em, units_per_em)
}

fn resolve_color_with_alpha(
    cpal: &CpalTable<'_>,
    palette_index: u16,
    entry_index: u16,
    alpha: f32,
    foreground: PaintColor,
) -> PaintColor {
    let base = cpal
        .color(palette_index, entry_index, foreground)
        .unwrap_or(foreground);
    let combined_a = ((f32::from(base.a) * alpha.clamp(0.0, 1.0))
        .round()
        .clamp(0.0, 255.0)) as u8;
    base.with_alpha(combined_a)
}

fn resolve_gradient_stops(
    color_line: &ColrColorLine,
    cpal: &CpalTable<'_>,
    palette_index: u16,
    foreground: PaintColor,
) -> Vec<GradientStop> {
    color_line
        .stops
        .iter()
        .map(|s| {
            let color =
                resolve_color_with_alpha(cpal, palette_index, s.palette_index, s.alpha, foreground);
            GradientStop::new(s.stop_offset.clamp(0.0, 1.0), color)
        })
        .collect()
}

/// Compute the canonical OpenType linear gradient endpoint `p1'` by projecting `(p1 - p0)` onto
/// the vector perpendicular to `(p2 - p0)`.
fn canonical_linear_gradient_end(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) -> (f64, f64) {
    let vx = x2 - x0;
    let vy = y2 - y0;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-12 {
        return (x1, y1);
    }
    // Unit normal perpendicular to (p2 - p0) is (-vy, vx) / len.
    let nx = -vy;
    let ny = vx;
    let dot = (x1 - x0) * nx + (y1 - y0) * ny;
    let scale = dot / len_sq;
    (x0 + nx * scale, y0 + ny * scale)
}

/// Convert a leaf paint (`Solid`, `LinearGradient`, `RadialGradient`, `SweepGradient`) into a [`PaintBrush`].
fn paint_as_brush(
    paint: &ColrPaint,
    cpal: &CpalTable<'_>,
    palette_index: u16,
    foreground: PaintColor,
) -> Option<PaintBrush> {
    match paint {
        ColrPaint::Solid {
            palette_index: entry_idx,
            alpha,
        } => {
            let color =
                resolve_color_with_alpha(cpal, palette_index, *entry_idx, *alpha, foreground);
            Some(PaintBrush::Solid(color))
        }
        ColrPaint::LinearGradient {
            color_line,
            x0,
            y0,
            x1,
            y1,
            x2,
            y2,
        } => {
            let (ex, ey) = canonical_linear_gradient_end(*x0, *y0, *x1, *y1, *x2, *y2);
            let stops = resolve_gradient_stops(color_line, cpal, palette_index, foreground);
            Some(PaintBrush::LinearGradient {
                x0: *x0,
                y0: *y0,
                x1: ex,
                y1: ey,
                stops,
                spread: color_line.extend,
            })
        }
        ColrPaint::RadialGradient {
            color_line,
            x0,
            y0,
            radius0,
            x1,
            y1,
            radius1,
        } => {
            let stops = resolve_gradient_stops(color_line, cpal, palette_index, foreground);
            let r = radius1.max(*radius0).max(0.0);
            Some(PaintBrush::RadialGradient {
                cx: *x1,
                cy: *y1,
                r,
                fx: *x0,
                fy: *y0,
                stops,
                spread: color_line.extend,
            })
        }
        ColrPaint::SweepGradient {
            color_line,
            center_x,
            center_y,
            start_angle_deg,
            ..
        } => {
            let stops = resolve_gradient_stops(color_line, cpal, palette_index, foreground);
            Some(PaintBrush::ConicalGradient {
                cx: *center_x,
                cy: *center_y,
                start_angle: *start_angle_deg,
                stops,
            })
        }
        _ => None,
    }
}

fn lower_colr_paint_to_layer_node<F>(
    paint: &ColrPaint,
    cpal: &CpalTable<'_>,
    palette_index: u16,
    foreground: PaintColor,
    fill_bounds: RectPx,
    outline_resolver: &mut F,
) -> LayerNode
where
    F: FnMut(u16) -> Option<VectorPath>,
{
    match paint {
        ColrPaint::ColrLayers { layers } => {
            let children = layers
                .iter()
                .map(|layer| {
                    lower_colr_paint_to_layer_node(
                        layer,
                        cpal,
                        palette_index,
                        foreground,
                        fill_bounds,
                        outline_resolver,
                    )
                })
                .collect();
            LayerNode::group(children)
        }
        ColrPaint::Glyph { glyph_id, paint } => {
            let path = outline_resolver(*glyph_id)
                .unwrap_or_else(|| fallback_glyph_path(fill_bounds.width.max(1.0)));
            if let Some(brush) = paint_as_brush(paint, cpal, palette_index, foreground) {
                return LayerNode::leaf(vec![PaintCommand::FillPath {
                    path,
                    fill_rule: FillRule::NonZero,
                    brush,
                }]);
            }
            let child_bounds = path.bounding_box().unwrap_or(fill_bounds);
            let child = lower_colr_paint_to_layer_node(
                paint,
                cpal,
                palette_index,
                foreground,
                child_bounds,
                outline_resolver,
            );
            LayerNode::Clip {
                shape: ClipShape::VectorPath {
                    path,
                    fill_rule: FillRule::NonZero,
                },
                child: Box::new(child),
            }
        }
        ColrPaint::Transform { matrix, paint } => {
            let child = lower_colr_paint_to_layer_node(
                paint,
                cpal,
                palette_index,
                foreground,
                fill_bounds,
                outline_resolver,
            );
            LayerNode::Transform {
                matrix: *matrix,
                child: Box::new(child),
            }
        }
        ColrPaint::Composite {
            mode,
            source,
            backdrop,
        } => {
            let backdrop_node = lower_colr_paint_to_layer_node(
                backdrop,
                cpal,
                palette_index,
                foreground,
                fill_bounds,
                outline_resolver,
            );
            let source_node = lower_colr_paint_to_layer_node(
                source,
                cpal,
                palette_index,
                foreground,
                fill_bounds,
                outline_resolver,
            );
            let blend_mode = mode.to_paint_blend_mode();
            let blended_source = if blend_mode == BlendMode::Normal {
                source_node
            } else {
                LayerNode::Opacity {
                    opacity: 1.0,
                    blend_mode,
                    child: Box::new(source_node),
                }
            };
            LayerNode::isolation_group(1.0, BlendMode::Normal, vec![backdrop_node, blended_source])
        }
        leaf => {
            if let Some(brush) = paint_as_brush(leaf, cpal, palette_index, foreground) {
                LayerNode::leaf(vec![PaintCommand::FillRect {
                    rect: fill_bounds,
                    brush,
                }])
            } else {
                LayerNode::group(Vec::new())
            }
        }
    }
}
