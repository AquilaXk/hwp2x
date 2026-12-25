//! Pure-Rust TrueType Auto-Hinter, Analytical SDF/MSDF Glyph Generator,
//! OpenType `gvar` Variable Outline Interpolator & WOFF 2.0 Transform Decoder.
//!
//! This module provides four tightly integrated, zero-`unsafe`, 100% `wasm32`-safe
//! font geometry & rasterization subsystems:
//!
//! 1. [`auto_hinter`]: Pure-Rust Latin + CJK/Hangul auto-hinter with horizontal &
//!    vertical stem detection, blue-zone overshoot suppression, Hangul/CJK
//!    em-square box alignment, minimum stem contrast enforcement (`>= 1 px`), and
//!    contour-local Inferred Unreferenced Point (IUP) smooth interpolation.
//! 2. [`sdf_msdf`]: Exact analytical Signed Distance Field (SDF), Pseudo-SDF (PSDF),
//!    Multi-Channel Signed Distance Field (MSDF), and Multi-Channel + True SDF (MTSDF)
//!    glyph generator using exact Cardano/Vieta depressed-cubic quadratic Bezier
//!    solvers, corner-angle edge coloring (`R`/`G`/`B`), `median(r, g, b)`
//!    reconstruction verification, and skyline-packed RGBA8 atlas tiles.
//! 3. [`gvar_interp`]: Pure-Rust OpenType `gvar` (Glyph Variations Table) parser &
//!    outline interpolator supporting shared/private tuple variation headers,
//!    intermediate regions, packed point numbers, packed delta runs, contour-local
//!    IUP interpolation, and phantom point metric deltas.
//! 4. [`woff2_transform`]: W3C WOFF 2.0 header & 64-known-tag directory parser,
//!    `UIntBase128` + `255UInt16` codecs, and transformed `glyf`/`loca` 7-substream
//!    reconstructor (with inverse encoder and SFNT assembly).

pub mod auto_hinter;
pub mod gvar_interp;
pub mod sdf_msdf;
pub mod woff2_transform;

#[cfg(test)]
mod tests;

use crate::paint::VectorPath;
use crate::renderer::shaping::adv::var_font::VariableFontFace;

pub use auto_hinter::{
    AutoHintMetrics, AutoHinter, AxisEdge, AxisSegment, BlueZone, BlueZoneApplication,
    BlueZoneKind, BlueZoneSet, CjkHangulZoneCalibrator, DetectedStem, LatinBlueZoneCalibrator,
    ScriptHintProfile, SegmentDirection, StandardStemWidths, StemOrientation,
    classify_char_script_hint, hint_glyph_outline, infer_script_from_outline,
    interpolate_untouched_points_1d, min_hinted_stem_width, stem_grid_alignment_error,
};
pub use gvar_interp::{
    DecodedTupleVariation, GlyphVariationSet, GvarBuilder, GvarError, GvarGlyphSpec, GvarHeader,
    GvarTable, GvarTupleSpec, InterpolatedGlyphOutline, PhantomPoints, PointNumberSet, TupleRegion,
    TupleVariationHeader, apply_gvar_iup_contour, compute_tuple_scalar, decode_packed_deltas,
    decode_packed_point_numbers, encode_packed_deltas, encode_packed_point_numbers,
};
pub use sdf_msdf::{
    AtlasTilePlacement, ColoredContour, ColoredSegment, EdgeColor, MsdfErrorCorrectionMode,
    MsdfGeneratorConfig, MsdfReconstructionReport, SdfAtlas, SdfAtlasPacker, SignedDistance,
    assign_edge_colors, generate_glyph_sdf, median3, signed_distance_cubic_bezier,
    signed_distance_line, signed_distance_quad_bezier, solve_cubic_real,
    verify_msdf_reconstruction,
};
pub use woff2_transform::{
    CompositeComponent, CompositeGlyphInput, GlyphTransformInput, ReconstructedGlyfLoca,
    ReconstructedGlyphInfo, ReconstructedGlyphKind, SimpleGlyphInput, TransformedGlyfHeader,
    WOFF2_HEADER_SIZE, WOFF2_KNOWN_TAGS, WOFF2_SIGNATURE, Woff2CollectionDirectory,
    Woff2CollectionFontEntry, Woff2Directory, Woff2Error, Woff2Header, Woff2TableEntry,
    assemble_sfnt_from_tables, decode_triplet, encode_transformed_glyf, encode_triplet,
    encode_woff2_header_and_directory, parse_transformed_glyf_header, parse_woff2_directory,
    parse_woff2_header, read_255_uint16, read_uint_base128, reconstruct_woff2_glyf_loca,
    write_255_uint16, write_uint_base128,
};

// ============================================================================
// 1. Unified Error Type
// ============================================================================

/// Unified error type returned by [`FontRasterHintEngine`] operations.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RasterHintError {
    #[error("invalid raster configuration: {0}")]
    InvalidConfig(&'static str),
    #[error("malformed TrueType simple glyph data: {0}")]
    MalformedGlyphOutline(&'static str),
    #[error("gvar variation error: {0}")]
    Gvar(#[from] GvarError),
    #[error("WOFF2 transform error: {0}")]
    Woff2(#[from] Woff2Error),
    #[error("atlas capacity exceeded while packing glyph {glyph_id} ({width}x{height})")]
    AtlasOverflow {
        glyph_id: u32,
        width: u32,
        height: u32,
    },
}

// ============================================================================
// 2. Hinting Modes & Configuration
// ============================================================================

/// Grid-fitting / auto-hinting mode controlling axis quantization and LCD subpixel handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HintingMode {
    /// Disable grid fitting completely; scale outline geometry linearly.
    None,
    /// Minimal vertical-only blue-zone alignment without aggressive stem snapping.
    Slight,
    /// FreeType-style light auto-hinting: vertical (Y) stem & blue-zone grid fitting,
    /// preserving original horizontal advance widths and kerning rhythm.
    #[default]
    AutoLight,
    /// Full 2D auto-hinting: both vertical (Y) and horizontal (X) stem snapping,
    /// blue-zone alignment, and rounded horizontal metrics.
    AutoFull,
    /// LCD RGB subpixel auto-hinting: full integer-pixel Y snapping paired with
    /// 1/3-pixel horizontal subpixel grid fitting and 5-tap LCD filtering.
    SubpixelLcd,
}

impl HintingMode {
    /// Returns `true` if vertical (Y-axis) stem & blue-zone hinting is active.
    #[inline]
    pub const fn uses_vertical_hinting(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Returns `true` if horizontal (X-axis) stem grid fitting is active.
    #[inline]
    pub const fn uses_horizontal_hinting(self) -> bool {
        matches!(self, Self::AutoFull | Self::SubpixelLcd)
    }

    /// Returns `true` if this mode targets RGB LCD subpixel rendering.
    #[inline]
    pub const fn is_subpixel(self) -> bool {
        matches!(self, Self::SubpixelLcd)
    }

    /// Vertical pixel grid step (in pixels).
    #[inline]
    pub const fn vertical_grid_step(self) -> f64 {
        match self {
            Self::None => 0.0,
            Self::Slight => 0.5,
            Self::AutoLight | Self::AutoFull | Self::SubpixelLcd => 1.0,
        }
    }

    /// Horizontal pixel grid step (in pixels). `0.0` indicates unquantized X.
    #[inline]
    pub const fn horizontal_grid_step(self) -> f64 {
        match self {
            Self::None | Self::Slight | Self::AutoLight => 0.0,
            Self::AutoFull => 1.0,
            Self::SubpixelLcd => 1.0 / 3.0,
        }
    }

    /// Normalized 5-tap FIR color-fringe reduction filter weights `[1/9, 2/9, 3/9, 2/9, 1/9]`
    /// used when converting 3x horizontal coverage into RGB LCD subpixel triples.
    #[inline]
    pub const fn lcd_filter_weights(self) -> [f64; 5] {
        [1.0 / 9.0, 2.0 / 9.0, 3.0 / 9.0, 2.0 / 9.0, 1.0 / 9.0]
    }
}

/// Output field variant for analytical distance field generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SdfMode {
    /// Single-channel exact analytical signed distance field (replicated across R/G/B, A=255).
    Sdf,
    /// Single-channel pseudo-signed distance field with mitered endpoint extensions.
    Psdf,
    /// Three-channel Multi-Channel Signed Distance Field (`R`/`G`/`B`, A=255) preserving sharp corners.
    #[default]
    Msdf,
    /// Four-channel MSDF + exact single-channel SDF in the Alpha channel (`MTSDF`).
    Mtsdf,
}

/// Unified configuration for glyph hinting, variable coordinate evaluation, and SDF/MSDF generation.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphRasterConfig {
    /// Target size in pixels per EM (e.g., `12.0`, `16.0`, `32.0`).
    pub ppem: f64,
    /// Font design units per EM (commonly `1000` for CFF/OTF or `2048` for TrueType).
    pub units_per_em: u16,
    /// Grid-fitting mode.
    pub hinting_mode: HintingMode,
    /// Script-specific hinting profile (`Auto`, `Latin`, `Hangul`, `CjkIdeograph`, `CjkKana`).
    pub script_hint: ScriptHintProfile,
    /// Distance field channel mode (`Sdf`, `Psdf`, `Msdf`, `Mtsdf`).
    pub sdf_mode: SdfMode,
    /// Total signed distance range represented across `[0, 255]` in output pixels (default `4.0`).
    pub sdf_spread_px: f64,
    /// Extra border padding (in pixels) added around glyph bounds in SDF output.
    pub sdf_padding_px: u32,
    /// Minimum corner turning angle in radians to treat a contour vertex as a sharp corner (default `0.25`).
    pub edge_angle_threshold_rad: f64,
    /// Minimum snapped stem thickness in pixels (default `1.0`).
    pub min_stem_width_px: f64,
    /// Enable Latin blue-zone / CJK square-box alignment.
    pub enable_blue_zones: bool,
    /// Apply subtle stem darkening below `16 ppem` to improve contrast on light backgrounds.
    pub enable_stem_darkening: bool,
    /// Subpixel fractional horizontal shift in `[-0.5, 0.5]` pixels.
    pub subpixel_shift_x: f64,
    /// Subpixel fractional vertical shift in `[-0.5, 0.5]` pixels.
    pub subpixel_shift_y: f64,
    /// Normalized OpenType variation axis coordinates in `[-1.0, 1.0]`.
    pub variation_coords: Vec<f32>,
}

impl Default for GlyphRasterConfig {
    fn default() -> Self {
        Self {
            ppem: 16.0,
            units_per_em: 1000,
            hinting_mode: HintingMode::AutoLight,
            script_hint: ScriptHintProfile::Auto,
            sdf_mode: SdfMode::Msdf,
            sdf_spread_px: 4.0,
            sdf_padding_px: 2,
            edge_angle_threshold_rad: 0.25,
            min_stem_width_px: 1.0,
            enable_blue_zones: true,
            enable_stem_darkening: true,
            subpixel_shift_x: 0.0,
            subpixel_shift_y: 0.0,
            variation_coords: Vec::new(),
        }
    }
}

impl GlyphRasterConfig {
    /// Create a configuration targeting a specific pixel size (`ppem`) and `units_per_em`.
    pub fn new(ppem: f64, units_per_em: u16) -> Self {
        Self {
            ppem,
            units_per_em: units_per_em.max(1),
            ..Self::default()
        }
    }

    /// Builder: set [`HintingMode`].
    #[must_use]
    pub const fn with_hinting_mode(mut self, mode: HintingMode) -> Self {
        self.hinting_mode = mode;
        self
    }

    /// Builder: set [`ScriptHintProfile`].
    #[must_use]
    pub const fn with_script_hint(mut self, profile: ScriptHintProfile) -> Self {
        self.script_hint = profile;
        self
    }

    /// Builder: set [`SdfMode`] and spread in pixels.
    #[must_use]
    pub const fn with_sdf(mut self, mode: SdfMode, spread_px: f64, padding_px: u32) -> Self {
        self.sdf_mode = mode;
        self.sdf_spread_px = spread_px;
        self.sdf_padding_px = padding_px;
        self
    }

    /// Builder: set normalized variation coordinates.
    #[must_use]
    pub fn with_variation_coords(mut self, coords: Vec<f32>) -> Self {
        self.variation_coords = coords;
        self
    }

    /// Font-unit to pixel conversion scale factor `ppem / units_per_em`.
    #[inline]
    pub fn scale_factor(&self) -> f64 {
        let upem = f64::from(self.units_per_em.max(1));
        if self.ppem.is_finite() && self.ppem > 0.0 {
            self.ppem / upem
        } else {
            1.0 / upem
        }
    }

    /// Validate all numeric parameters before executing hinting or SDF pipelines.
    pub fn validate(&self) -> Result<(), RasterHintError> {
        if !self.ppem.is_finite() || self.ppem <= 0.0 || self.ppem > 4096.0 {
            return Err(RasterHintError::InvalidConfig(
                "ppem must be finite and within (0, 4096]",
            ));
        }
        if self.units_per_em == 0 {
            return Err(RasterHintError::InvalidConfig(
                "units_per_em must be non-zero",
            ));
        }
        if !self.sdf_spread_px.is_finite() || self.sdf_spread_px <= 0.0 {
            return Err(RasterHintError::InvalidConfig(
                "sdf_spread_px must be finite and > 0",
            ));
        }
        if !self.min_stem_width_px.is_finite() || self.min_stem_width_px <= 0.0 {
            return Err(RasterHintError::InvalidConfig(
                "min_stem_width_px must be finite and > 0",
            ));
        }
        if !self.edge_angle_threshold_rad.is_finite() || self.edge_angle_threshold_rad < 0.0 {
            return Err(RasterHintError::InvalidConfig(
                "edge_angle_threshold_rad must be finite and >= 0",
            ));
        }
        Ok(())
    }

    /// Derive an [`MsdfGeneratorConfig`] aligned with this raster configuration.
    pub fn to_msdf_config(&self) -> MsdfGeneratorConfig {
        MsdfGeneratorConfig {
            mode: self.sdf_mode,
            spread_px: self.sdf_spread_px,
            padding_px: self.sdf_padding_px,
            corner_angle_threshold_rad: self.edge_angle_threshold_rad,
            error_correction: MsdfErrorCorrectionMode::EdgePriority,
            edge_coloring_seed: 0,
            overlap_support: true,
        }
    }
}

// ============================================================================
// 3. Core 2D Geometry & Glyph Outline Representation
// ============================================================================

/// 2D floating-point coordinate in font design units or pixel space.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point2D {
    pub x: f64,
    pub y: f64,
}

impl Point2D {
    /// Construct a new 2D point.
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Origin `(0.0, 0.0)`.
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }

    #[inline]
    pub fn scale(self, s: f64) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
        }
    }

    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    /// 2D scalar cross product `self.x * other.y - self.y * other.x`.
    #[inline]
    pub fn cross(self, other: Self) -> f64 {
        self.x * other.y - self.y * other.x
    }

    #[inline]
    pub fn len_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    pub fn len(self) -> f64 {
        self.len_sq().sqrt()
    }

    #[inline]
    pub fn dist(self, other: Self) -> f64 {
        self.sub(other).len()
    }

    /// Unit-length vector, or `(0.0, 0.0)` if near-zero length.
    #[inline]
    pub fn normalized(self) -> Self {
        let l = self.len();
        if l > 1e-12 {
            Self {
                x: self.x / l,
                y: self.y / l,
            }
        } else {
            Self::ZERO
        }
    }

    /// Linear interpolation `(1 - t) * self + t * other`.
    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }

    /// Midpoint `(self + other) * 0.5`.
    #[inline]
    pub fn midpoint(self, other: Self) -> Self {
        Self {
            x: 0.5 * (self.x + other.x),
            y: 0.5 * (self.y + other.y),
        }
    }

    /// Orthogonal vector rotated +90° (`(-y, x)`) or -90° (`(y, -x)`).
    #[inline]
    pub fn ortho(self, ccw: bool) -> Self {
        if ccw {
            Self {
                x: -self.y,
                y: self.x,
            }
        } else {
            Self {
                x: self.y,
                y: -self.x,
            }
        }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// Axis-aligned 2D bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphBounds {
    pub x_min: f64,
    pub y_min: f64,
    pub x_max: f64,
    pub y_max: f64,
}

impl Default for GlyphBounds {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl GlyphBounds {
    /// Inverted empty sentinel bounds ready for accumulation via [`Self::include_point`].
    pub const EMPTY: Self = Self {
        x_min: f64::INFINITY,
        y_min: f64::INFINITY,
        x_max: f64::NEG_INFINITY,
        y_max: f64::NEG_INFINITY,
    };

    /// Construct bounds from explicit extents.
    #[inline]
    pub const fn new(x_min: f64, y_min: f64, x_max: f64, y_max: f64) -> Self {
        Self {
            x_min,
            y_min,
            x_max,
            y_max,
        }
    }

    /// Returns `true` if the bounding box contains at least one finite point.
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.x_min.is_finite()
            && self.y_min.is_finite()
            && self.x_max.is_finite()
            && self.y_max.is_finite()
            && self.x_min <= self.x_max
            && self.y_min <= self.y_max
    }

    #[inline]
    pub fn width(&self) -> f64 {
        if self.is_valid() {
            (self.x_max - self.x_min).max(0.0)
        } else {
            0.0
        }
    }

    #[inline]
    pub fn height(&self) -> f64 {
        if self.is_valid() {
            (self.y_max - self.y_min).max(0.0)
        } else {
            0.0
        }
    }

    #[inline]
    pub fn center(&self) -> Point2D {
        if self.is_valid() {
            Point2D::new(
                0.5 * (self.x_min + self.x_max),
                0.5 * (self.y_min + self.y_max),
            )
        } else {
            Point2D::ZERO
        }
    }

    #[inline]
    pub fn include_point(&mut self, p: Point2D) {
        if p.x < self.x_min {
            self.x_min = p.x;
        }
        if p.y < self.y_min {
            self.y_min = p.y;
        }
        if p.x > self.x_max {
            self.x_max = p.x;
        }
        if p.y > self.y_max {
            self.y_max = p.y;
        }
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        if !self.is_valid() {
            return other;
        }
        if !other.is_valid() {
            return self;
        }
        Self {
            x_min: self.x_min.min(other.x_min),
            y_min: self.y_min.min(other.y_min),
            x_max: self.x_max.max(other.x_max),
            y_max: self.y_max.max(other.y_max),
        }
    }

    #[inline]
    pub fn pad(self, margin: f64) -> Self {
        if !self.is_valid() {
            return self;
        }
        Self {
            x_min: self.x_min - margin,
            y_min: self.y_min - margin,
            x_max: self.x_max + margin,
            y_max: self.y_max + margin,
        }
    }
}

/// Contour orientation in Y-up font coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindingDirection {
    /// Positive signed area in Y-up space (standard exterior contour in CFF / math).
    CounterClockwise,
    /// Negative signed area in Y-up space (standard exterior contour in TrueType `glyf`).
    Clockwise,
    /// Degenerate zero-area contour.
    Degenerate,
}

/// TrueType/Quadratic outline control point with explicit on-curve flag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutlinePoint {
    pub x: f64,
    pub y: f64,
    pub on_curve: bool,
}

impl OutlinePoint {
    #[inline]
    pub const fn on_curve(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            on_curve: true,
        }
    }

    #[inline]
    pub const fn off_curve(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            on_curve: false,
        }
    }

    #[inline]
    pub const fn point(self) -> Point2D {
        Point2D {
            x: self.x,
            y: self.y,
        }
    }
}

/// Explicit curve primitive decomposed from an [`OutlineContour`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OutlineSegment {
    /// Straight line segment from `p0` to `p1`.
    Line { p0: Point2D, p1: Point2D },
    /// Quadratic Bezier curve with control point `p1`.
    Quad {
        p0: Point2D,
        p1: Point2D,
        p2: Point2D,
    },
    /// Cubic Bezier curve with control points `p1`, `p2`.
    Cubic {
        p0: Point2D,
        p1: Point2D,
        p2: Point2D,
        p3: Point2D,
    },
}

impl OutlineSegment {
    /// Starting endpoint `B(0)`.
    #[inline]
    pub const fn start(&self) -> Point2D {
        match *self {
            Self::Line { p0, .. } | Self::Quad { p0, .. } | Self::Cubic { p0, .. } => p0,
        }
    }

    /// Ending endpoint `B(1)`.
    #[inline]
    pub const fn end(&self) -> Point2D {
        match *self {
            Self::Line { p1, .. } => p1,
            Self::Quad { p2, .. } => p2,
            Self::Cubic { p3, .. } => p3,
        }
    }

    /// Evaluate position `B(t)` at parameter `t in [0, 1]`.
    pub fn eval(&self, t: f64) -> Point2D {
        let u = 1.0 - t;
        match *self {
            Self::Line { p0, p1 } => p0.lerp(p1, t),
            Self::Quad { p0, p1, p2 } => Point2D::new(
                u * u * p0.x + 2.0 * u * t * p1.x + t * t * p2.x,
                u * u * p0.y + 2.0 * u * t * p1.y + t * t * p2.y,
            ),
            Self::Cubic { p0, p1, p2, p3 } => {
                let u2 = u * u;
                let t2 = t * t;
                Point2D::new(
                    u2 * u * p0.x + 3.0 * u2 * t * p1.x + 3.0 * u * t2 * p2.x + t2 * t * p3.x,
                    u2 * u * p0.y + 3.0 * u2 * t * p1.y + 3.0 * u * t2 * p2.y + t2 * t * p3.y,
                )
            }
        }
    }

    /// Evaluate first derivative `B'(t)` at parameter `t in [0, 1]`.
    pub fn deriv(&self, t: f64) -> Point2D {
        let u = 1.0 - t;
        match *self {
            Self::Line { p0, p1 } => p1.sub(p0),
            Self::Quad { p0, p1, p2 } => Point2D::new(
                2.0 * (u * (p1.x - p0.x) + t * (p2.x - p1.x)),
                2.0 * (u * (p1.y - p0.y) + t * (p2.y - p1.y)),
            ),
            Self::Cubic { p0, p1, p2, p3 } => Point2D::new(
                3.0 * (u * u * (p1.x - p0.x) + 2.0 * u * t * (p2.x - p1.x) + t * t * (p3.x - p2.x)),
                3.0 * (u * u * (p1.y - p0.y) + 2.0 * u * t * (p2.y - p1.y) + t * t * (p3.y - p2.y)),
            ),
        }
    }

    /// Outgoing unit tangent at `t = 0`, falling back cleanly when a control handle coincides with `p0`.
    pub fn start_direction(&self) -> Point2D {
        let d = self.deriv(0.0);
        if d.len_sq() > 1e-18 {
            return d.normalized();
        }
        match *self {
            Self::Line { p0, p1 } => p1.sub(p0).normalized(),
            Self::Quad { p0, p2, .. } => p2.sub(p0).normalized(),
            Self::Cubic { p0, p2, p3, .. } => {
                let d2 = p2.sub(p0);
                if d2.len_sq() > 1e-18 {
                    d2.normalized()
                } else {
                    p3.sub(p0).normalized()
                }
            }
        }
    }

    /// Incoming unit tangent at `t = 1`, falling back cleanly when a control handle coincides with the end.
    pub fn end_direction(&self) -> Point2D {
        let d = self.deriv(1.0);
        if d.len_sq() > 1e-18 {
            return d.normalized();
        }
        match *self {
            Self::Line { p0, p1 } => p1.sub(p0).normalized(),
            Self::Quad { p0, p2, .. } => p2.sub(p0).normalized(),
            Self::Cubic { p0, p1, p3, .. } => {
                let d2 = p3.sub(p1);
                if d2.len_sq() > 1e-18 {
                    d2.normalized()
                } else {
                    p3.sub(p0).normalized()
                }
            }
        }
    }

    /// Reverse segment orientation so `start` and `end` swap.
    pub const fn reversed(&self) -> Self {
        match *self {
            Self::Line { p0, p1 } => Self::Line { p0: p1, p1: p0 },
            Self::Quad { p0, p1, p2 } => Self::Quad { p0: p2, p1, p2: p0 },
            Self::Cubic { p0, p1, p2, p3 } => Self::Cubic {
                p0: p3,
                p1: p2,
                p2: p1,
                p3: p0,
            },
        }
    }

    /// De Casteljau split at parameter `t in (0, 1)` into `(left, right)`.
    pub fn split(&self, t: f64) -> (Self, Self) {
        match *self {
            Self::Line { p0, p1 } => {
                let mid = p0.lerp(p1, t);
                (Self::Line { p0, p1: mid }, Self::Line { p0: mid, p1 })
            }
            Self::Quad { p0, p1, p2 } => {
                let q0 = p0.lerp(p1, t);
                let q1 = p1.lerp(p2, t);
                let r = q0.lerp(q1, t);
                (
                    Self::Quad { p0, p1: q0, p2: r },
                    Self::Quad { p0: r, p1: q1, p2 },
                )
            }
            Self::Cubic { p0, p1, p2, p3 } => {
                let q0 = p0.lerp(p1, t);
                let q1 = p1.lerp(p2, t);
                let q2 = p2.lerp(p3, t);
                let r0 = q0.lerp(q1, t);
                let r1 = q1.lerp(q2, t);
                let s = r0.lerp(r1, t);
                (
                    Self::Cubic {
                        p0,
                        p1: q0,
                        p2: r0,
                        p3: s,
                    },
                    Self::Cubic {
                        p0: s,
                        p1: r1,
                        p2: q2,
                        p3,
                    },
                )
            }
        }
    }

    /// Split a segment into three equal-parameter pieces (`[0, 1/3]`, `[1/3, 2/3]`, `[2/3, 1]`).
    /// Used by MSDF coloring when a contour has only 1 edge and 1 corner.
    pub fn split_thirds(&self) -> [Self; 3] {
        let (first, rest) = self.split(1.0 / 3.0);
        let (second, third) = rest.split(0.5);
        [first, second, third]
    }

    /// Returns `true` if the segment is effectively zero-length.
    pub fn is_degenerate(&self) -> bool {
        match *self {
            Self::Line { p0, p1 } => p0.sub(p1).len_sq() < 1e-18,
            Self::Quad { p0, p1, p2 } => p0.sub(p1).len_sq() < 1e-18 && p1.sub(p2).len_sq() < 1e-18,
            Self::Cubic { p0, p1, p2, p3 } => {
                p0.sub(p1).len_sq() < 1e-18
                    && p1.sub(p2).len_sq() < 1e-18
                    && p2.sub(p3).len_sq() < 1e-18
            }
        }
    }

    /// Tight analytical bounding box of this segment.
    pub fn bounds(&self) -> GlyphBounds {
        let mut b = GlyphBounds::EMPTY;
        b.include_point(self.start());
        b.include_point(self.end());
        match *self {
            Self::Line { .. } => {}
            Self::Quad { p0, p1, p2 } => {
                let denom_x = p0.x - 2.0 * p1.x + p2.x;
                if denom_x.abs() > 1e-12 {
                    let tx = (p0.x - p1.x) / denom_x;
                    if tx > 0.0 && tx < 1.0 {
                        b.include_point(self.eval(tx));
                    }
                }
                let denom_y = p0.y - 2.0 * p1.y + p2.y;
                if denom_y.abs() > 1e-12 {
                    let ty = (p0.y - p1.y) / denom_y;
                    if ty > 0.0 && ty < 1.0 {
                        b.include_point(self.eval(ty));
                    }
                }
            }
            Self::Cubic { p0, p1, p2, p3 } => {
                // Include control hull extremes conservatively plus extrema roots.
                for axis_vals in [[p0.x, p1.x, p2.x, p3.x], [p0.y, p1.y, p2.y, p3.y]] {
                    let a = -axis_vals[0] + 3.0 * axis_vals[1] - 3.0 * axis_vals[2] + axis_vals[3];
                    let bb = 2.0 * (axis_vals[0] - 2.0 * axis_vals[1] + axis_vals[2]);
                    let c = axis_vals[1] - axis_vals[0];
                    if a.abs() > 1e-12 {
                        let disc = bb * bb - 4.0 * a * c;
                        if disc >= 0.0 {
                            let s = disc.sqrt();
                            for t in [(-bb - s) / (2.0 * a), (-bb + s) / (2.0 * a)] {
                                if t > 0.0 && t < 1.0 {
                                    b.include_point(self.eval(t));
                                }
                            }
                        }
                    } else if bb.abs() > 1e-12 {
                        let t = -c / bb;
                        if t > 0.0 && t < 1.0 {
                            b.include_point(self.eval(t));
                        }
                    }
                }
            }
        }
        b
    }

    /// Signed area contribution of this curve under Green's theorem:
    /// `0.5 * integral(x dy - y dx)` from `t = 0` to `t = 1`.
    pub fn signed_area_contribution(&self) -> f64 {
        match *self {
            Self::Line { p0, p1 } => 0.5 * (p0.x * p1.y - p1.x * p0.y),
            Self::Quad { p0, p1, p2 } => {
                // Exact Green's theorem formula for quadratic Bezier:
                // 1/6 * (2*(p0×p1 + p1×p2) + p0×p2)
                let c01 = p0.cross(p1);
                let c12 = p1.cross(p2);
                let c02 = p0.cross(p2);
                (2.0 * (c01 + c12) + c02) / 6.0
            }
            Self::Cubic { p0, p1, p2, p3 } => {
                // Exact Green's theorem formula for cubic Bezier:
                // 1/20 * (6*p0×p1 + 3*p0×p2 + p0×p3 + 3*p1×p2 + 3*p1×p3 + 6*p2×p3)
                (6.0 * p0.cross(p1)
                    + 3.0 * p0.cross(p2)
                    + p0.cross(p3)
                    + 3.0 * p1.cross(p2)
                    + 3.0 * p1.cross(p3)
                    + 6.0 * p2.cross(p3))
                    / 20.0
            }
        }
    }

    /// Flatten this segment into line-segment endpoints for scanline coverage or winding queries.
    pub fn flatten(&self, steps: usize, out: &mut Vec<(Point2D, Point2D)>) {
        match *self {
            Self::Line { p0, p1 } => {
                if !self.is_degenerate() {
                    out.push((p0, p1));
                }
            }
            Self::Quad { .. } | Self::Cubic { .. } => {
                let n = steps.max(2);
                let mut prev = self.start();
                for i in 1..=n {
                    let t = (i as f64) / (n as f64);
                    let cur = self.eval(t);
                    if prev.sub(cur).len_sq() > 1e-18 {
                        out.push((prev, cur));
                        prev = cur;
                    }
                }
            }
        }
    }
}

/// Closed TrueType contour stored as cyclic on-curve / off-curve control points.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OutlineContour {
    pub points: Vec<OutlinePoint>,
}

impl OutlineContour {
    /// Create a contour from a vector of [`OutlinePoint`]s.
    pub const fn new(points: Vec<OutlinePoint>) -> Self {
        Self { points }
    }

    /// Construct a closed axis-aligned rectangular contour (CCW in Y-up space by default).
    pub fn rect(x_min: f64, y_min: f64, x_max: f64, y_max: f64, ccw: bool) -> Self {
        let pts = if ccw {
            vec![
                OutlinePoint::on_curve(x_min, y_min),
                OutlinePoint::on_curve(x_max, y_min),
                OutlinePoint::on_curve(x_max, y_max),
                OutlinePoint::on_curve(x_min, y_max),
            ]
        } else {
            vec![
                OutlinePoint::on_curve(x_min, y_min),
                OutlinePoint::on_curve(x_min, y_max),
                OutlinePoint::on_curve(x_max, y_max),
                OutlinePoint::on_curve(x_max, y_min),
            ]
        };
        Self { points: pts }
    }

    /// Number of control points in this contour.
    #[inline]
    pub fn len(&self) -> usize {
        self.points.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Decompose this TrueType quadratic contour into explicit [`OutlineSegment`]s,
    /// inserting implicit on-curve midpoints between consecutive off-curve points.
    pub fn to_segments(&self) -> Vec<OutlineSegment> {
        let n = self.points.len();
        if n < 2 {
            return Vec::new();
        }

        let mut segs = Vec::with_capacity(n);

        // Locate the first on-curve point. If none exist (all off-curve contour),
        // synthesize a virtual starting midpoint between the last and first points.
        let first_on = self.points.iter().position(|p| p.on_curve);
        let (start_pt, start_idx) = match first_on {
            Some(idx) => (self.points[idx].point(), idx),
            None => (
                self.points[n - 1].point().midpoint(self.points[0].point()),
                0,
            ),
        };

        let mut cur_on = start_pt;
        let mut pending_off: Option<Point2D> = None;

        let offset_base = if first_on.is_some() { start_idx + 1 } else { 0 };

        for step in 0..n {
            let idx = (offset_base + step) % n;
            let pt = self.points[idx];
            let p = pt.point();
            if pt.on_curve {
                if let Some(ctrl) = pending_off.take() {
                    let seg = OutlineSegment::Quad {
                        p0: cur_on,
                        p1: ctrl,
                        p2: p,
                    };
                    if !seg.is_degenerate() {
                        segs.push(seg);
                    }
                } else {
                    let seg = OutlineSegment::Line { p0: cur_on, p1: p };
                    if !seg.is_degenerate() {
                        segs.push(seg);
                    }
                }
                cur_on = p;
            } else if let Some(prev_ctrl) = pending_off {
                let mid = prev_ctrl.midpoint(p);
                let seg = OutlineSegment::Quad {
                    p0: cur_on,
                    p1: prev_ctrl,
                    p2: mid,
                };
                if !seg.is_degenerate() {
                    segs.push(seg);
                }
                cur_on = mid;
                pending_off = Some(p);
            } else {
                pending_off = Some(p);
            }
        }

        // Close contour back to start_pt if an off-curve point remained pending.
        if let Some(ctrl) = pending_off {
            let seg = OutlineSegment::Quad {
                p0: cur_on,
                p1: ctrl,
                p2: start_pt,
            };
            if !seg.is_degenerate() {
                segs.push(seg);
            }
        } else if cur_on.sub(start_pt).len_sq() > 1e-18 {
            segs.push(OutlineSegment::Line {
                p0: cur_on,
                p1: start_pt,
            });
        }

        segs
    }

    /// Exact signed area computed via Green's theorem over all contour segments.
    /// Positive for CCW in Y-up coordinates, negative for CW.
    pub fn signed_area(&self) -> f64 {
        self.to_segments()
            .iter()
            .map(OutlineSegment::signed_area_contribution)
            .sum()
    }

    /// Contour winding direction in Y-up coordinates.
    pub fn winding(&self) -> WindingDirection {
        let area = self.signed_area();
        if area > 1e-9 {
            WindingDirection::CounterClockwise
        } else if area < -1e-9 {
            WindingDirection::Clockwise
        } else {
            WindingDirection::Degenerate
        }
    }

    /// Reverse point ordering in place, flipping winding orientation.
    pub fn reverse(&mut self) {
        self.points.reverse();
    }

    /// Tight bounding box of this contour.
    pub fn bounds(&self) -> GlyphBounds {
        let mut b = GlyphBounds::EMPTY;
        for seg in self.to_segments() {
            b = b.union(seg.bounds());
        }
        if !b.is_valid() {
            for pt in &self.points {
                b.include_point(pt.point());
            }
        }
        b
    }

    /// Return a scaled copy of this contour.
    pub fn scaled(&self, sx: f64, sy: f64) -> Self {
        Self {
            points: self
                .points
                .iter()
                .map(|p| OutlinePoint {
                    x: p.x * sx,
                    y: p.y * sy,
                    on_curve: p.on_curve,
                })
                .collect(),
        }
    }

    /// Return a translated copy of this contour.
    pub fn translated(&self, dx: f64, dy: f64) -> Self {
        Self {
            points: self
                .points
                .iter()
                .map(|p| OutlinePoint {
                    x: p.x + dx,
                    y: p.y + dy,
                    on_curve: p.on_curve,
                })
                .collect(),
        }
    }
}

/// Complete vector glyph outline with contours and horizontal advance metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphOutline {
    pub contours: Vec<OutlineContour>,
    pub units_per_em: u16,
    pub advance_width: f64,
    pub left_side_bearing: f64,
}

impl Default for GlyphOutline {
    fn default() -> Self {
        Self {
            contours: Vec::new(),
            units_per_em: 1000,
            advance_width: 0.0,
            left_side_bearing: 0.0,
        }
    }
}

impl GlyphOutline {
    /// Create a new glyph outline.
    pub fn new(
        contours: Vec<OutlineContour>,
        units_per_em: u16,
        advance_width: f64,
        left_side_bearing: f64,
    ) -> Self {
        Self {
            contours,
            units_per_em: units_per_em.max(1),
            advance_width,
            left_side_bearing,
        }
    }

    /// Total number of control points across all contours.
    pub fn total_point_count(&self) -> usize {
        self.contours.iter().map(OutlineContour::len).sum()
    }

    /// Returns `true` if the glyph contains no contours or no points.
    pub fn is_empty(&self) -> bool {
        self.total_point_count() == 0
    }

    /// Tight bounding box covering every curve in this glyph.
    pub fn bounds(&self) -> GlyphBounds {
        let mut b = GlyphBounds::EMPTY;
        for c in &self.contours {
            b = b.union(c.bounds());
        }
        b
    }

    /// Scale all contours and horizontal metrics by `(sx, sy)`.
    pub fn scaled(&self, sx: f64, sy: f64) -> Self {
        Self {
            contours: self.contours.iter().map(|c| c.scaled(sx, sy)).collect(),
            units_per_em: self.units_per_em,
            advance_width: self.advance_width * sx,
            left_side_bearing: self.left_side_bearing * sx,
        }
    }

    /// Translate all contours by `(dx, dy)`.
    pub fn translated(&self, dx: f64, dy: f64) -> Self {
        Self {
            contours: self.contours.iter().map(|c| c.translated(dx, dy)).collect(),
            units_per_em: self.units_per_em,
            advance_width: self.advance_width,
            left_side_bearing: self.left_side_bearing + dx,
        }
    }

    /// Extract all explicit [`OutlineSegment`]s across every contour.
    pub fn to_segments(&self) -> Vec<OutlineSegment> {
        let mut out = Vec::new();
        for c in &self.contours {
            out.extend(c.to_segments());
        }
        out
    }

    /// Convert this outline into the renderer's [`VectorPath`] IR.
    pub fn to_vector_path(&self) -> VectorPath {
        let mut path = VectorPath::default();
        for contour in &self.contours {
            let segs = contour.to_segments();
            if let Some(first) = segs.first() {
                let s = first.start();
                path.move_to(s.x, s.y);
                for seg in &segs {
                    match *seg {
                        OutlineSegment::Line { p1, .. } => {
                            path.line_to(p1.x, p1.y);
                        }
                        OutlineSegment::Quad { p1, p2, .. } => {
                            path.quad_to(p1.x, p1.y, p2.x, p2.y);
                        }
                        OutlineSegment::Cubic { p1, p2, p3, .. } => {
                            path.cubic_to(p1.x, p1.y, p2.x, p2.y, p3.x, p3.y);
                        }
                    }
                }
                path.close();
            }
        }
        path
    }

    /// Compute the exact non-zero winding number of point `q` with respect to this glyph outline.
    pub fn winding_number(&self, q: Point2D) -> i32 {
        let mut edges = Vec::new();
        for contour in &self.contours {
            for seg in contour.to_segments() {
                seg.flatten(16, &mut edges);
            }
        }
        winding_number_edges(&edges, q)
    }

    /// Returns `true` if `q` lies inside the glyph under the non-zero winding rule.
    pub fn contains_nonzero(&self, q: Point2D) -> bool {
        self.winding_number(q) != 0
    }

    /// Extract a [`GlyphOutline`] from a parsed [`ttf_parser::Face`].
    pub fn from_ttf_face(face: &ttf_parser::Face<'_>, glyph_id: u16) -> Option<Self> {
        let gid = ttf_parser::GlyphId(glyph_id);
        let mut builder = TtfOutlineCollector::default();
        face.outline_glyph(gid, &mut builder)?;
        let advance_width = f64::from(face.glyph_hor_advance(gid).unwrap_or(0));
        let lsb = f64::from(face.glyph_hor_side_bearing(gid).unwrap_or(0));
        Some(Self {
            contours: builder.contours,
            units_per_em: face.units_per_em().max(1),
            advance_width,
            left_side_bearing: lsb,
        })
    }

    /// Parse a raw TrueType simple `glyf` record into a [`GlyphOutline`].
    pub fn from_raw_glyf_simple(
        glyf_record: &[u8],
        units_per_em: u16,
        advance_width: f64,
        left_side_bearing: f64,
    ) -> Result<Self, RasterHintError> {
        if glyf_record.is_empty() {
            return Ok(Self::new(
                Vec::new(),
                units_per_em,
                advance_width,
                left_side_bearing,
            ));
        }
        if glyf_record.len() < 10 {
            return Err(RasterHintError::MalformedGlyphOutline(
                "glyf header shorter than 10 bytes",
            ));
        }
        let num_contours = i16::from_be_bytes([glyf_record[0], glyf_record[1]]);
        if num_contours < 0 {
            return Err(RasterHintError::MalformedGlyphOutline(
                "composite glyph passed to simple glyph parser",
            ));
        }
        let n_contours = num_contours as usize;
        if n_contours == 0 {
            return Ok(Self::new(
                Vec::new(),
                units_per_em,
                advance_width,
                left_side_bearing,
            ));
        }
        let end_pts_end = 10usize
            .checked_add(n_contours * 2)
            .ok_or(RasterHintError::MalformedGlyphOutline("endPts overflow"))?;
        if end_pts_end + 2 > glyf_record.len() {
            return Err(RasterHintError::MalformedGlyphOutline(
                "truncated endPtsOfContours",
            ));
        }

        let mut end_pts = Vec::with_capacity(n_contours);
        let mut prev_end: Option<u16> = None;
        for i in 0..n_contours {
            let off = 10 + i * 2;
            let ep = u16::from_be_bytes([glyf_record[off], glyf_record[off + 1]]);
            if let Some(prev) = prev_end
                && ep <= prev
            {
                return Err(RasterHintError::MalformedGlyphOutline(
                    "non-increasing endPtsOfContours",
                ));
            }
            prev_end = Some(ep);
            end_pts.push(ep);
        }
        let total_points = usize::from(*end_pts.last().unwrap_or(&0)) + 1;

        let instr_len = usize::from(u16::from_be_bytes([
            glyf_record[end_pts_end],
            glyf_record[end_pts_end + 1],
        ]));
        let mut cursor = end_pts_end
            .checked_add(2)
            .and_then(|v| v.checked_add(instr_len))
            .ok_or(RasterHintError::MalformedGlyphOutline(
                "instruction length overflow",
            ))?;
        if cursor > glyf_record.len() {
            return Err(RasterHintError::MalformedGlyphOutline(
                "truncated glyph instructions",
            ));
        }

        // Decode simple glyph flags with repeat expansion.
        let mut flags = Vec::with_capacity(total_points);
        while flags.len() < total_points {
            let flag = *glyf_record
                .get(cursor)
                .ok_or(RasterHintError::MalformedGlyphOutline("truncated flags"))?;
            cursor += 1;
            flags.push(flag);
            if (flag & 0x08) != 0 {
                let repeat = usize::from(*glyf_record.get(cursor).ok_or(
                    RasterHintError::MalformedGlyphOutline("truncated flag repeat count"),
                )?);
                cursor += 1;
                if flags.len() + repeat > total_points {
                    return Err(RasterHintError::MalformedGlyphOutline(
                        "flag repeat exceeds total point count",
                    ));
                }
                for _ in 0..repeat {
                    flags.push(flag);
                }
            }
        }

        // Decode X coordinates.
        let mut xs = Vec::with_capacity(total_points);
        let mut x: i32 = 0;
        for &flag in &flags {
            let short = (flag & 0x02) != 0;
            let same_or_pos = (flag & 0x10) != 0;
            let dx = if short {
                let b = i32::from(*glyf_record.get(cursor).ok_or(
                    RasterHintError::MalformedGlyphOutline("truncated x short vector"),
                )?);
                cursor += 1;
                if same_or_pos { b } else { -b }
            } else if same_or_pos {
                0
            } else {
                let s = glyf_record
                    .get(cursor..cursor + 2)
                    .ok_or(RasterHintError::MalformedGlyphOutline("truncated x delta"))?;
                cursor += 2;
                i32::from(i16::from_be_bytes([s[0], s[1]]))
            };
            x += dx;
            xs.push(x);
        }

        // Decode Y coordinates.
        let mut ys = Vec::with_capacity(total_points);
        let mut y: i32 = 0;
        for &flag in &flags {
            let short = (flag & 0x04) != 0;
            let same_or_pos = (flag & 0x20) != 0;
            let dy = if short {
                let b = i32::from(*glyf_record.get(cursor).ok_or(
                    RasterHintError::MalformedGlyphOutline("truncated y short vector"),
                )?);
                cursor += 1;
                if same_or_pos { b } else { -b }
            } else if same_or_pos {
                0
            } else {
                let s = glyf_record
                    .get(cursor..cursor + 2)
                    .ok_or(RasterHintError::MalformedGlyphOutline("truncated y delta"))?;
                cursor += 2;
                i32::from(i16::from_be_bytes([s[0], s[1]]))
            };
            y += dy;
            ys.push(y);
        }

        let mut contours = Vec::with_capacity(n_contours);
        let mut start = 0usize;
        for ep in end_pts {
            let end = usize::from(ep);
            let mut pts = Vec::with_capacity(end - start + 1);
            for i in start..=end {
                pts.push(OutlinePoint {
                    x: f64::from(xs[i]),
                    y: f64::from(ys[i]),
                    on_curve: (flags[i] & 0x01) != 0,
                });
            }
            contours.push(OutlineContour::new(pts));
            start = end + 1;
        }

        Ok(Self::new(
            contours,
            units_per_em,
            advance_width,
            left_side_bearing,
        ))
    }

    /// Supersampled grayscale coverage rasterizer (`width * height` bytes, `0..=255`).
    /// Rasterizes in Y-up pixel space over `[origin_x, origin_x + width] x [origin_y, origin_y + height]`,
    /// writing row `0` at the top (`origin_y + height`).
    pub fn rasterize_gray8(
        &self,
        width: u32,
        height: u32,
        origin_x: f64,
        origin_y: f64,
        oversample: u32,
    ) -> Vec<u8> {
        let w = width as usize;
        let h = height as usize;
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let ss = oversample.clamp(1, 8) as usize;
        let mut edges = Vec::new();
        for c in &self.contours {
            for seg in c.to_segments() {
                seg.flatten(12, &mut edges);
            }
        }
        let mut out = vec![0u8; w * h];
        let inv_ss = 1.0 / (ss as f64);
        let total_samples = (ss * ss) as f64;
        for row in 0..h {
            // Row 0 corresponds to top edge `origin_y + height`.
            let py_base = origin_y + ((h - 1 - row) as f64);
            for col in 0..w {
                let px_base = origin_x + (col as f64);
                let mut hits = 0usize;
                for sy in 0..ss {
                    let y = py_base + (sy as f64 + 0.5) * inv_ss;
                    for sx in 0..ss {
                        let x = px_base + (sx as f64 + 0.5) * inv_ss;
                        if winding_number_edges(&edges, Point2D::new(x, y)) != 0 {
                            hits += 1;
                        }
                    }
                }
                let cov = ((hits as f64) / total_samples * 255.0).round();
                out[row * w + col] = cov.clamp(0.0, 255.0) as u8;
            }
        }
        out
    }

    /// RGB LCD subpixel coverage rasterizer (`width * height * 3` bytes) using 3x horizontal
    /// supersampling followed by the 5-tap FIR color-fringe reduction filter `[1/9, 2/9, 3/9, 2/9, 1/9]`.
    pub fn rasterize_subpixel_lcd_rgb(
        &self,
        width: u32,
        height: u32,
        origin_x: f64,
        origin_y: f64,
        filter_weights: [f64; 5],
    ) -> Vec<u8> {
        let w = width as usize;
        let h = height as usize;
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let sub_w = w * 3;
        let mut edges = Vec::new();
        for c in &self.contours {
            for seg in c.to_segments() {
                seg.flatten(12, &mut edges);
            }
        }

        let mut rgb = vec![0u8; w * h * 3];
        let mut row_sub = vec![0.0f64; sub_w];
        let vertical_ss = 4usize;
        let inv_v = 1.0 / (vertical_ss as f64);

        for row in 0..h {
            let py_base = origin_y + ((h - 1 - row) as f64);
            for (sx, slot) in row_sub.iter_mut().enumerate() {
                let x = origin_x + (sx as f64 + 0.5) / 3.0;
                let mut hits = 0usize;
                for sy in 0..vertical_ss {
                    let y = py_base + (sy as f64 + 0.5) * inv_v;
                    if winding_number_edges(&edges, Point2D::new(x, y)) != 0 {
                        hits += 1;
                    }
                }
                *slot = (hits as f64) * inv_v;
            }

            // Apply 5-tap FIR filter across the subpixel row.
            for sx in 0..sub_w {
                let mut acc = 0.0;
                for (tap_idx, &weight) in filter_weights.iter().enumerate() {
                    let offset = tap_idx as isize - 2;
                    let idx = sx as isize + offset;
                    if idx >= 0 && (idx as usize) < sub_w {
                        acc += row_sub[idx as usize] * weight;
                    }
                }
                rgb[row * sub_w + sx] = (acc * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        rgb
    }
}

/// Helper for computing non-zero winding number over flattened directed line edges.
pub(crate) fn winding_number_edges(edges: &[(Point2D, Point2D)], q: Point2D) -> i32 {
    let mut winding = 0i32;
    for &(p0, p1) in edges {
        if p0.y <= q.y {
            if p1.y > q.y {
                let is_left = (p1.x - p0.x) * (q.y - p0.y) - (q.x - p0.x) * (p1.y - p0.y);
                if is_left > 0.0 {
                    winding += 1;
                }
            }
        } else if p1.y <= q.y {
            let is_left = (p1.x - p0.x) * (q.y - p0.y) - (q.x - p0.x) * (p1.y - p0.y);
            if is_left < 0.0 {
                winding -= 1;
            }
        }
    }
    winding
}

/// Internal `ttf_parser::OutlineBuilder` converting font outlines into [`OutlineContour`]s.
#[derive(Default)]
struct TtfOutlineCollector {
    contours: Vec<OutlineContour>,
    current: Vec<OutlinePoint>,
}

impl ttf_parser::OutlineBuilder for TtfOutlineCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        if !self.current.is_empty() {
            let pts = std::mem::take(&mut self.current);
            self.contours.push(OutlineContour::new(pts));
        }
        self.current
            .push(OutlinePoint::on_curve(f64::from(x), f64::from(y)));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.current
            .push(OutlinePoint::on_curve(f64::from(x), f64::from(y)));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.current
            .push(OutlinePoint::off_curve(f64::from(x1), f64::from(y1)));
        self.current
            .push(OutlinePoint::on_curve(f64::from(x), f64::from(y)));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        // Approximate cubic Bezier with two quadratic segments using midpoint elevation.
        let p0 = self
            .current
            .last()
            .map(|p| p.point())
            .unwrap_or(Point2D::ZERO);
        let p1 = Point2D::new(f64::from(x1), f64::from(y1));
        let p2 = Point2D::new(f64::from(x2), f64::from(y2));
        let p3 = Point2D::new(f64::from(x), f64::from(y));
        let q0 = p0.lerp(p1, 0.75);
        let q1 = p3.lerp(p2, 0.75);
        let mid = q0.midpoint(q1);
        self.current.push(OutlinePoint::off_curve(q0.x, q0.y));
        self.current.push(OutlinePoint::on_curve(mid.x, mid.y));
        self.current.push(OutlinePoint::off_curve(q1.x, q1.y));
        self.current.push(OutlinePoint::on_curve(p3.x, p3.y));
    }

    fn close(&mut self) {
        if self.current.len() > 1 {
            let first = self.current[0];
            let last = *self.current.last().unwrap_or(&first);
            if first.on_curve
                && last.on_curve
                && (first.x - last.x).abs() < 1e-9
                && (first.y - last.y).abs() < 1e-9
            {
                self.current.pop();
            }
        }
        if !self.current.is_empty() {
            let pts = std::mem::take(&mut self.current);
            self.contours.push(OutlineContour::new(pts));
        }
    }
}

// ============================================================================
// 4. HintedOutline & SdfFieldOutput
// ============================================================================

/// Result of running the auto-hinter over a [`GlyphOutline`].
#[derive(Debug, Clone, PartialEq)]
pub struct HintedOutline {
    /// Grid-fitted outline in pixel coordinates.
    pub outline: GlyphOutline,
    /// Unhinted baseline outline linearly scaled to pixel coordinates.
    pub original_outline: GlyphOutline,
    /// Active hinting mode used to produce this outline.
    pub mode: HintingMode,
    /// Target size in pixels per EM.
    pub ppem: f64,
    /// Resolved script profile (`Latin`, `Hangul`, `CjkIdeograph`, or `CjkKana`).
    pub script_profile: ScriptHintProfile,
    /// Detected & snapped horizontal stems (controlling Y coordinates).
    pub detected_h_stems: Vec<DetectedStem>,
    /// Detected & snapped vertical stems (controlling X coordinates).
    pub detected_v_stems: Vec<DetectedStem>,
    /// Blue-zone / square-box alignments applied during hinting.
    pub blue_zones_applied: Vec<BlueZoneApplication>,
    /// Effective hinted horizontal advance width in pixels.
    pub hinted_advance_width: f64,
    /// Effective hinted left side bearing in pixels.
    pub hinted_lsb: f64,
    /// Horizontal adjustment delta `hinted_advance - original_advance`.
    pub metrics_delta_x: f64,
    /// Vertical baseline/box alignment shift applied in pixels.
    pub metrics_delta_y: f64,
}

impl HintedOutline {
    /// Convert the grid-fitted outline to a [`VectorPath`].
    pub fn to_vector_path(&self) -> VectorPath {
        self.outline.to_vector_path()
    }

    /// Tight bounding box of the hinted pixel-space outline.
    pub fn bounds(&self) -> GlyphBounds {
        self.outline.bounds()
    }

    /// Total number of detected horizontal + vertical stems.
    #[inline]
    pub fn stem_count(&self) -> usize {
        self.detected_h_stems.len() + self.detected_v_stems.len()
    }

    /// Rasterize the hinted outline to a grayscale coverage buffer (`0..=255`).
    pub fn rasterize_coverage(&self, padding_px: u32, oversample: u32) -> (u32, u32, Vec<u8>) {
        let bounds = self.bounds();
        if !bounds.is_valid() {
            return (0, 0, Vec::new());
        }
        let pad = f64::from(padding_px);
        let x0 = (bounds.x_min - pad).floor();
        let y0 = (bounds.y_min - pad).floor();
        let x1 = (bounds.x_max + pad).ceil();
        let y1 = (bounds.y_max + pad).ceil();
        let width = ((x1 - x0).max(1.0)) as u32;
        let height = ((y1 - y0).max(1.0)) as u32;
        let buf = self
            .outline
            .rasterize_gray8(width, height, x0, y0, oversample);
        (width, height, buf)
    }

    /// Rasterize the hinted outline to an RGB LCD subpixel coverage buffer (`width * height * 3`).
    pub fn rasterize_lcd_rgb(&self, padding_px: u32) -> (u32, u32, Vec<u8>) {
        let bounds = self.bounds();
        if !bounds.is_valid() {
            return (0, 0, Vec::new());
        }
        let pad = f64::from(padding_px);
        let x0 = (bounds.x_min - pad).floor();
        let y0 = (bounds.y_min - pad).floor();
        let x1 = (bounds.x_max + pad).ceil();
        let y1 = (bounds.y_max + pad).ceil();
        let width = ((x1 - x0).max(1.0)) as u32;
        let height = ((y1 - y0).max(1.0)) as u32;
        let buf = self.outline.rasterize_subpixel_lcd_rgb(
            width,
            height,
            x0,
            y0,
            self.mode.lcd_filter_weights(),
        );
        (width, height, buf)
    }
}

/// Generated analytical SDF / PSDF / MSDF / MTSDF glyph distance field.
///
/// Signed distance convention:
/// - Positive distances lie **inside** the glyph contour (`> 0.0` -> encoded `> 127`).
/// - Zero distance lies **on** the contour boundary (`0.0` -> encoded `128`).
/// - Negative distances lie **outside** the glyph contour (`< 0.0` -> encoded `< 128`).
#[derive(Debug, Clone, PartialEq)]
pub struct SdfFieldOutput {
    /// Width of the generated field in texels.
    pub width: u32,
    /// Height of the generated field in texels.
    pub height: u32,
    /// Distance field mode (`Sdf`, `Psdf`, `Msdf`, or `Mtsdf`).
    pub mode: SdfMode,
    /// Distance spread represented across `[0.0, 1.0]` normalized channel range (in outline units/pixels).
    pub spread_px: f64,
    /// Outline-space X coordinate of the lower-left corner `(0, 0)` of the field.
    pub origin_x: f64,
    /// Outline-space Y coordinate of the lower-left corner `(0, 0)` of the field.
    pub origin_y: f64,
    /// Packed RGBA8 texels in top-to-bottom row-major order (`width * height * 4` bytes).
    pub rgba8: Vec<u8>,
    /// Exact unquantized floating-point per-channel distances `[r, g, b, true_sdf]` in the same row-major order.
    pub raw_distances: Vec<[f64; 4]>,
    /// Number of detected sharp corners across all contours.
    pub corner_count: usize,
    /// Number of colored outline segments evaluated.
    pub edge_count: usize,
}

impl SdfFieldOutput {
    /// Sample the packed RGBA8 pixel at `(x, y)` where `y = 0` is the top row.
    pub fn sample_rgba8(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let slice = self.rgba8.get(idx..idx + 4)?;
        Some([slice[0], slice[1], slice[2], slice[3]])
    }

    /// Reconstruct the normalized `[0.0, 1.0]` signed distance at integer texel `(x, y)`
    /// via `median(r, g, b)` (for MSDF/MTSDF) or the `r` channel (for SDF/PSDF).
    pub fn sample_median_normalized(&self, x: u32, y: u32) -> Option<f64> {
        let px = self.sample_rgba8(x, y)?;
        let r = f64::from(px[0]) / 255.0;
        let g = f64::from(px[1]) / 255.0;
        let b = f64::from(px[2]) / 255.0;
        match self.mode {
            SdfMode::Sdf | SdfMode::Psdf => Some(r),
            SdfMode::Msdf | SdfMode::Mtsdf => Some(median3(r, g, b)),
        }
    }

    /// Reconstruct the signed distance in outline units at integer texel `(x, y)`.
    pub fn sample_median_distance(&self, x: u32, y: u32) -> Option<f64> {
        let norm = self.sample_median_normalized(x, y)?;
        Some((norm - 0.5) * self.spread_px)
    }

    /// Bilinearly sample the packed RGBA8 channels at continuous texel coordinates `(fx, fy)`
    /// (`0 <= fx <= width - 1`, `0 <= fy <= height - 1`) and return `median(r, g, b)` in `[0.0, 1.0]`.
    pub fn sample_bilinear_median(&self, fx: f64, fy: f64) -> f64 {
        if self.width == 0 || self.height == 0 {
            return 0.0;
        }
        let max_x = f64::from(self.width - 1);
        let max_y = f64::from(self.height - 1);
        let cx = fx.clamp(0.0, max_x);
        let cy = fy.clamp(0.0, max_y);
        let x0 = cx.floor() as u32;
        let y0 = cy.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = cx - f64::from(x0);
        let ty = cy - f64::from(y0);

        let p00 = self.sample_rgba8(x0, y0).unwrap_or([0; 4]);
        let p10 = self.sample_rgba8(x1, y0).unwrap_or([0; 4]);
        let p01 = self.sample_rgba8(x0, y1).unwrap_or([0; 4]);
        let p11 = self.sample_rgba8(x1, y1).unwrap_or([0; 4]);

        let mut ch = [0.0f64; 3];
        for c in 0..3 {
            let v00 = f64::from(p00[c]) / 255.0;
            let v10 = f64::from(p10[c]) / 255.0;
            let v01 = f64::from(p01[c]) / 255.0;
            let v11 = f64::from(p11[c]) / 255.0;
            let top = v00 + (v10 - v00) * tx;
            let bot = v01 + (v11 - v01) * tx;
            ch[c] = top + (bot - top) * ty;
        }

        match self.mode {
            SdfMode::Sdf | SdfMode::Psdf => ch[0],
            SdfMode::Msdf | SdfMode::Mtsdf => median3(ch[0], ch[1], ch[2]),
        }
    }

    /// Reconstruct a zoomed anti-aliased alpha bitmap (`(width * upscale) x (height * upscale)`)
    /// from the packed SDF/MSDF field using bilinear channel sampling + `median(r, g, b)`.
    pub fn reconstruct_alpha_bitmap(&self, upscale: u32) -> (u32, u32, Vec<u8>) {
        let scale = upscale.max(1);
        let out_w = self.width.saturating_mul(scale);
        let out_h = self.height.saturating_mul(scale);
        if out_w == 0 || out_h == 0 {
            return (0, 0, Vec::new());
        }
        let screen_px_range = (self.spread_px * f64::from(scale)).max(1.0);
        let mut alpha = vec![0u8; (out_w as usize) * (out_h as usize)];
        for oy in 0..out_h {
            let fy = (f64::from(oy) + 0.5) / f64::from(scale) - 0.5;
            for ox in 0..out_w {
                let fx = (f64::from(ox) + 0.5) / f64::from(scale) - 0.5;
                let sd = self.sample_bilinear_median(fx, fy);
                let screen_dist = screen_px_range * (sd - 0.5);
                let opacity = (screen_dist + 0.5).clamp(0.0, 1.0);
                alpha[(oy as usize) * (out_w as usize) + (ox as usize)] =
                    (opacity * 255.0).round() as u8;
            }
        }
        (out_w, out_h, alpha)
    }

    /// Deterministic FNV-1a 64-bit digest of the packed RGBA8 texels.
    pub fn deterministic_hash(&self) -> u64 {
        fnv1a_hash_bytes(&self.rgba8)
    }
}

// ============================================================================
// 5. FontRasterHintEngine — Unified Orchestrator
// ============================================================================

/// Combined output of [`FontRasterHintEngine::process_glyph`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessedGlyphOutput {
    /// Optional `gvar`-interpolated design-space outline (present when variation data was applied).
    pub variable_outline: Option<InterpolatedGlyphOutline>,
    /// Auto-hinted pixel-space outline.
    pub hinted: HintedOutline,
    /// Analytical SDF/MSDF field rendered from the hinted outline.
    pub sdf: SdfFieldOutput,
    /// Deterministic 64-bit hash combining hinted geometry and packed SDF bytes.
    pub pipeline_hash: u64,
}

/// High-level font hinting, analytical SDF/MSDF, `gvar` interpolation & WOFF2 transform engine.
#[derive(Debug, Clone)]
pub struct FontRasterHintEngine {
    pub config: GlyphRasterConfig,
    pub hinter: AutoHinter,
}

impl Default for FontRasterHintEngine {
    fn default() -> Self {
        Self::new(GlyphRasterConfig::default())
    }
}

impl FontRasterHintEngine {
    /// Create a new engine with the supplied [`GlyphRasterConfig`].
    pub fn new(config: GlyphRasterConfig) -> Self {
        Self {
            config,
            hinter: AutoHinter::default(),
        }
    }

    /// Calibrate Latin blue zones from design-space font metrics (`ascender`, `descender`, `cap_height`, `x_height`).
    pub fn calibrate_latin_metrics(
        &mut self,
        units_per_em: u16,
        ascender: f64,
        descender: f64,
        cap_height: f64,
        x_height: f64,
    ) {
        self.config.units_per_em = units_per_em.max(1);
        let zones = LatinBlueZoneCalibrator::from_font_metrics(
            units_per_em,
            ascender,
            descender,
            cap_height,
            x_height,
        );
        self.hinter.set_latin_blue_zones(zones);
    }

    /// Calibrate CJK/Hangul em-square alignment zones from design-space ascender/descender metrics.
    pub fn calibrate_cjk_metrics(&mut self, units_per_em: u16, ascender: f64, descender: f64) {
        self.config.units_per_em = units_per_em.max(1);
        let zones = CjkHangulZoneCalibrator::from_font_metrics(units_per_em, ascender, descender);
        self.hinter.set_cjk_blue_zones(zones);
    }

    /// Hint a single [`GlyphOutline`] according to `self.config`.
    pub fn hint_outline(&self, outline: &GlyphOutline) -> Result<HintedOutline, RasterHintError> {
        self.config.validate()?;
        Ok(self.hinter.hint_outline(outline, &self.config))
    }

    /// Generate an analytical SDF/PSDF/MSDF/MTSDF field for `outline` (typically pixel-space).
    pub fn generate_sdf(&self, outline: &GlyphOutline) -> Result<SdfFieldOutput, RasterHintError> {
        self.config.validate()?;
        let msdf_cfg = self.config.to_msdf_config();
        Ok(generate_glyph_sdf(outline, &msdf_cfg))
    }

    /// Interpolate a variable glyph outline through a parsed [`GvarTable`].
    pub fn interpolate_variable_outline(
        &self,
        gvar: &GvarTable<'_>,
        gid: u16,
        base_outline: &GlyphOutline,
        phantom: PhantomPoints,
    ) -> Result<InterpolatedGlyphOutline, RasterHintError> {
        let out =
            gvar.interpolate_outline(gid, base_outline, phantom, &self.config.variation_coords)?;
        Ok(out)
    }

    /// Normalize user-space axis settings via [`VariableFontFace`] (`fvar` + `avar`) and
    /// interpolate the glyph outline through `gvar`.
    pub fn interpolate_with_face(
        &self,
        var_face: &VariableFontFace<'_>,
        gvar: &GvarTable<'_>,
        gid: u16,
        base_outline: &GlyphOutline,
        phantom: PhantomPoints,
        axis_settings: &[([u8; 4], f64)],
    ) -> Result<InterpolatedGlyphOutline, RasterHintError> {
        let out =
            gvar.interpolate_with_var_face(var_face, gid, base_outline, phantom, axis_settings)?;
        Ok(out)
    }

    /// Parse a WOFF 2.0 header and table directory.
    pub fn parse_woff2_directory(
        &self,
        woff2_bytes: &[u8],
    ) -> Result<Woff2Directory, RasterHintError> {
        Ok(parse_woff2_directory(woff2_bytes)?)
    }

    /// Reconstruct standard SFNT `glyf` and `loca` tables from a WOFF 2.0 transformed `glyf` stream.
    pub fn reconstruct_woff2_glyf_loca(
        &self,
        transformed_glyf: &[u8],
    ) -> Result<ReconstructedGlyfLoca, RasterHintError> {
        Ok(reconstruct_woff2_glyf_loca(transformed_glyf)?)
    }

    /// Pack a batch of `(glyph_id, SdfFieldOutput)` tiles into a single RGBA8 texture atlas.
    pub fn pack_sdf_atlas(
        &self,
        tiles: &[(u32, &SdfFieldOutput)],
        max_width: u32,
        max_height: u32,
        gutter_px: u32,
    ) -> Result<SdfAtlas, RasterHintError> {
        let mut packer = SdfAtlasPacker::new(max_width, max_height, gutter_px);
        for &(glyph_id, field) in tiles {
            if packer.insert(glyph_id, field).is_none() {
                return Err(RasterHintError::AtlasOverflow {
                    glyph_id,
                    width: field.width,
                    height: field.height,
                });
            }
        }
        Ok(packer.finish())
    }

    /// Execute the full pipeline: optional `gvar` outline interpolation -> auto-hinting ->
    /// analytical SDF/MSDF field generation, returning a deterministic digest.
    pub fn process_glyph(
        &self,
        gid: u16,
        base_outline: &GlyphOutline,
        gvar: Option<&GvarTable<'_>>,
        phantom: Option<PhantomPoints>,
    ) -> Result<ProcessedGlyphOutput, RasterHintError> {
        self.config.validate()?;

        let (effective_outline, variable_outline) = if let Some(gvar_table) = gvar {
            let ph = phantom.unwrap_or_else(|| PhantomPoints::from_outline(base_outline));
            let interp = gvar_table.interpolate_outline(
                gid,
                base_outline,
                ph,
                &self.config.variation_coords,
            )?;
            let cloned = interp.outline.clone();
            (cloned, Some(interp))
        } else {
            (base_outline.clone(), None)
        };

        let hinted = self.hinter.hint_outline(&effective_outline, &self.config);
        let msdf_cfg = self.config.to_msdf_config();
        let sdf = generate_glyph_sdf(&hinted.outline, &msdf_cfg);

        // Compute deterministic hash over both hinted control points and packed SDF bytes.
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        for c in &hinted.outline.contours {
            for pt in &c.points {
                let qx = (pt.x * 1024.0).round() as i64;
                let qy = (pt.y * 1024.0).round() as i64;
                hash = fnv1a_mix_bytes(hash, &qx.to_le_bytes());
                hash = fnv1a_mix_bytes(hash, &qy.to_le_bytes());
                hash = fnv1a_mix_bytes(hash, &[u8::from(pt.on_curve)]);
            }
        }
        hash = fnv1a_mix_bytes(hash, &sdf.rgba8);

        Ok(ProcessedGlyphOutput {
            variable_outline,
            hinted,
            sdf,
            pipeline_hash: hash,
        })
    }
}

/// Deterministic 64-bit FNV-1a hash helper.
#[inline]
pub(crate) fn fnv1a_hash_bytes(bytes: &[u8]) -> u64 {
    fnv1a_mix_bytes(0xCBF2_9CE4_8422_2325u64, bytes)
}

#[inline]
pub(crate) fn fnv1a_mix_bytes(mut state: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        state ^= u64::from(b);
        state = state.wrapping_mul(0x0000_0100_0000_01B3);
    }
    state
}
