//! Clean-Room Pixel-Parity Oracle & Perceptual Visual Regression Suite (`visual_diff_pro`).
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! - [`ssim_msssim`]: Exact **Wang-Bovik SSIM** (`11×11` separable Gaussian `σ = 1.5`, exact
//!   `l(x,y)`, `c(x,y)`, `s(x,y)` decomposition), **5-Scale MS-SSIM** (`2×2` low-pass pyramid with
//!   canonical weights `[0.0448, 0.2856, 0.3001, 0.2363, 0.1333]`), per-pixel SSIM/error maps, and
//!   **GMSD** edge-sharpness deviation.
//! - [`ciede2000_yiq`]: Exact **Sharma-Wu-Dalal (2005) CIEDE2000 (`ΔE00`)** (`sRGB -> XYZ D65 ->
//!   CIE L*a*b*` with exact `SL`, `SC`, `SH`, `RT` rotation term) + **Kotsarenko-Ramos YIQ**
//!   anti-aliasing-aware pixelmatch with **Vysniauskas (2009)** 3×3 luminance gradient extremum
//!   edge detection.
//! - [`region_cluster`]: Non-recursive **8-connected Union-Find** diff-region clustering with
//!   iterative dilation box merging, top-K severity ranking, and **4 diagnostic RGBA8 outputs**
//!   (`HeatmapOverlay` with Google AI Turbo colormap, `SideBySide`, `DifferenceAmplified`, and
//!   `AnnotatedBoundingBoxes` with pure-Rust 5×7 bitmap-font badges).
//! - [`layout_struct_diff`]: **Structural Layout-Box Diff Engine** comparing rendered page/document
//!   trees (`SceneLayerTree`, `PageLayerTree`, `PaintDocument`, or custom snapshots) to diagnose
//!   `BaselineShiftPx`, `LineWrapChanged`, `MissingGlyph`, `TableWidthDrift`, `ColorMismatch`, and
//!   `PageCountDelta` with bilingual **EN / KO** root-cause diagnostics and spatial pixel-region
//!   correlation.

pub mod ciede2000_yiq;
pub mod layout_struct_diff;
pub mod region_cluster;
pub mod ssim_msssim;

#[cfg(test)]
mod tests;

pub use ciede2000_yiq::{
    CIE_D65_XN, CIE_D65_YN, CIE_D65_ZN, CIE_LAB_EPSILON, CIE_LAB_KAPPA, CieLab, CieLch,
    Ciede2000Components, Ciede2000MapResult, Ciede2000Weights, ColorDriftSummary, DELTA_E_JND,
    DELTA_E_NOTICEABLE, DELTA_E_SEVERE, DeltaEHistogram, DeltaESeverityTier, LinearRgb, OklabColor,
    PixelDiffClass, YIQ_MAX_DELTA, YiqColor, YiqPixelmatchConfig, YiqPixelmatchResult,
    blend_rgba_over_backdrop_f64, cie76_lab, cie94_lab, ciede2000_color_ref, ciede2000_lab,
    ciede2000_lab_components, ciede2000_lab_weighted, ciede2000_paint_color, ciede2000_rgba8,
    ciede2000_srgb8, composite_rgba_over_backdrop, compute_ciede2000_map, compute_ciede2000_roi,
    compute_global_color_drift, compute_yiq_pixelmatch, is_antialiased_pixel, lab_to_srgb8,
    lab_to_xyz_d65, linear_rgb_to_xyz_d65, linear_to_srgb_channel, linear_to_srgb8, rgb_f64_to_yiq,
    rgba8_to_lab, srgb_channel_to_linear, srgb_u8_to_linear_lut, srgb8_to_lab, srgb8_to_linear,
    srgb8_to_oklab, srgb8_to_xyz_d65, srgb8_to_yiq, xyz_d65_to_lab, xyz_d65_to_linear_rgb,
    xyz_d65_to_srgb8, yiq_color_delta_rgba_signed, yiq_color_delta_unsigned,
};
pub use layout_struct_diff::{
    LayoutDocumentSnapshot, LayoutDriftCategory, LayoutDriftItem, LayoutDriftKind,
    LayoutDriftSeverity, LayoutGlyphBox, LayoutImageBox, LayoutPageSnapshot, LayoutShapeBox,
    LayoutStructDiffConfig, LayoutStructDiffReport, LayoutTableCellBox, LayoutTextRunBox,
    RegionRootCauseCorrelation, correlate_regions_with_layout_diffs, diff_layout_documents,
    diff_layout_pages,
};
pub use region_cluster::{
    AmplificationMode, ClusterDiffInput, DiagnosticImageKind, DiagnosticRenderInput,
    DiagnosticRenderOptions, DiagnosticRgbaImage, DiffRegion, DiffSeverityTier,
    RegionClusterConfig, RegionKindHint, RegionSeverityWeights, UnionFind, cluster_diff_regions,
    render_annotated_bounding_boxes, render_diagnostic_image, render_diagnostic_suite,
    render_difference_amplified, render_heatmap_overlay, render_side_by_side, turbo_colormap_rgb,
    turbo_colormap_u8,
};
pub use ssim_msssim::{
    BoundaryMode, DEFAULT_GMSD_T, DEFAULT_SSIM_DYNAMIC_RANGE, DEFAULT_SSIM_K1, DEFAULT_SSIM_K2,
    DEFAULT_SSIM_SIGMA, DEFAULT_SSIM_WINDOW_SIZE, GaussianKernel1D, GmsdResult,
    MS_SSIM_CANONICAL_WEIGHTS, MsSsimResult, MsSsimScaleMetrics, SsimChannelMode, SsimComponents,
    SsimConfig, SsimResult, compute_gmsd_rgba8, compute_ms_ssim_rgba8, compute_ssim_plane,
    compute_ssim_rgba8, convolve_separable_2d, downsample_2x2_lowpass,
};

use crate::error::Hwp2xError;
use crate::paint::fnv1a_64;
use crate::renderer::png_pro::{PngCodecError, PngProError, RasterSurface, decode_png_pro};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use thiserror::Error;

/// Maximum pixel budget accepted for a single visual diff comparison (`128M` pixels).
pub const MAX_VISUAL_DIFF_PIXELS: usize = 128 * 1024 * 1024;

/// Unified error type for the `renderer::visual_diff_pro` pipeline.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum VisualDiffError {
    #[error("invalid image dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },

    #[error("image dimensions exceed maximum pixel budget ({pixels} > {MAX_VISUAL_DIFF_PIXELS})")]
    ImageTooLarge { pixels: usize },

    #[error("RGBA8 buffer length mismatch: expected {expected} bytes, got {actual}")]
    BufferLengthMismatch { expected: usize, actual: usize },

    #[error(
        "image dimension mismatch: reference is {ref_w}x{ref_h}, candidate is {cand_w}x{cand_h}"
    )]
    DimensionMismatch {
        ref_w: u32,
        ref_h: u32,
        cand_w: u32,
        cand_h: u32,
    },

    #[error("PNG decode error: {0}")]
    PngDecode(#[from] PngCodecError),

    #[error("PNG pro error: {0}")]
    PngPro(#[from] PngProError),

    #[error("no pages supplied for multi-page visual diff")]
    EmptyDocument,
}

impl From<VisualDiffError> for Hwp2xError {
    fn from(err: VisualDiffError) -> Self {
        Self::InvalidFormat(err.to_string())
    }
}

/// Integer pixel rectangle used for ignore/mask regions in [`VisualDiffConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    #[inline]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Zero-copy borrowed view of a straight RGBA8 image (`rgba.len() == width * height * 4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffImageRef<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

impl<'a> DiffImageRef<'a> {
    /// Validate dimensions and byte length, returning a borrowed [`DiffImageRef`].
    pub fn new(width: u32, height: u32, rgba: &'a [u8]) -> Result<Self, VisualDiffError> {
        if width == 0 || height == 0 {
            return Err(VisualDiffError::InvalidDimensions { width, height });
        }
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or(VisualDiffError::InvalidDimensions { width, height })?;
        if pixels > MAX_VISUAL_DIFF_PIXELS {
            return Err(VisualDiffError::ImageTooLarge { pixels });
        }
        let expected = pixels
            .checked_mul(4)
            .ok_or(VisualDiffError::InvalidDimensions { width, height })?;
        if rgba.len() != expected {
            return Err(VisualDiffError::BufferLengthMismatch {
                expected,
                actual: rgba.len(),
            });
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Number of pixels `width * height`.
    #[inline]
    pub const fn pixel_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// Deterministic 64-bit FNV-1a hash of the RGBA8 buffer.
    #[inline]
    pub fn fnv1a_hash(&self) -> u64 {
        fnv1a_64(self.rgba)
    }

    /// Copy into an owned [`DiffImageOwned`].
    pub fn to_owned_image(&self) -> DiffImageOwned {
        DiffImageOwned {
            width: self.width,
            height: self.height,
            rgba: self.rgba.to_vec(),
        }
    }
}

/// Owned straight RGBA8 image container with adapters for [`RasterSurface`], RGB8, and PNG bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffImageOwned {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl DiffImageOwned {
    /// Construct from an owned straight RGBA8 byte buffer after validating dimensions.
    pub fn from_rgba8(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, VisualDiffError> {
        let _ = DiffImageRef::new(width, height, &rgba)?;
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Construct from an opaque RGB8 byte slice (`width * height * 3`), setting `alpha = 255`.
    pub fn from_rgb8(width: u32, height: u32, rgb: &[u8]) -> Result<Self, VisualDiffError> {
        if width == 0 || height == 0 {
            return Err(VisualDiffError::InvalidDimensions { width, height });
        }
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or(VisualDiffError::InvalidDimensions { width, height })?;
        if pixels > MAX_VISUAL_DIFF_PIXELS {
            return Err(VisualDiffError::ImageTooLarge { pixels });
        }
        let expected = pixels
            .checked_mul(3)
            .ok_or(VisualDiffError::InvalidDimensions { width, height })?;
        if rgb.len() != expected {
            return Err(VisualDiffError::BufferLengthMismatch {
                expected,
                actual: rgb.len(),
            });
        }
        let mut rgba = Vec::with_capacity(pixels * 4);
        for px in rgb.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Convert an hwp2x `png_pro` [`RasterSurface`] into a straight RGBA8 [`DiffImageOwned`].
    pub fn from_raster_surface(surface: &RasterSurface) -> Result<Self, VisualDiffError> {
        Self::from_rgba8(surface.width, surface.height, surface.to_rgba8())
    }

    /// Decode an RFC 2083 PNG byte stream via `png_pro::decode_png_pro` into a [`DiffImageOwned`].
    pub fn from_png_bytes(png_bytes: &[u8]) -> Result<Self, VisualDiffError> {
        let decoded = decode_png_pro(png_bytes)?;
        Self::from_rgba8(decoded.width, decoded.height, decoded.rgba8)
    }

    /// Borrow as a zero-copy [`DiffImageRef`].
    #[inline]
    pub fn as_diff_ref(&self) -> DiffImageRef<'_> {
        DiffImageRef {
            width: self.width,
            height: self.height,
            rgba: &self.rgba,
        }
    }
}

/// Strategy used when reference and candidate images have different pixel dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DimensionMismatchPolicy {
    /// Fail immediately with [`VisualDiffError::DimensionMismatch`].
    #[default]
    Error,
    /// Pad the smaller dimension(s) to `(max(w1, w2), max(h1, h2))` using `fill` RGBA8 color.
    PadToUnion { fill: [u8; 4] },
    /// Crop both images to their shared top-left intersection `(min(w1, w2), min(h1, h2))`.
    CropToIntersection,
}

/// Configurable regression gate thresholds determining PASS vs FAIL verdict.
///
/// Any `None` threshold is skipped during gate evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualDiffThresholds {
    /// Minimum required PSNR in dB (higher is better; `f64::INFINITY` for exact match).
    pub min_psnr_db: Option<f64>,
    /// Maximum allowed Mean Squared Error across RGB channels (`0.0..=65025.0`).
    pub max_mse: Option<f64>,
    /// Maximum allowed Mean Absolute Error across RGB channels (`0.0..=255.0`).
    pub max_mae: Option<f64>,
    /// Maximum allowed raw differing pixel percentage (`0.0..=100.0`).
    pub max_raw_diff_percent: Option<f64>,
    /// Maximum allowed AA-filtered differing pixel percentage (`0.0..=100.0`).
    pub max_aa_filtered_diff_percent: Option<f64>,
    /// Minimum required single-scale Wang-Bovik SSIM (`-1.0..=1.0`, `1.0` = identical).
    pub min_ssim: Option<f64>,
    /// Minimum required 5-scale MS-SSIM (`0.0..=1.0`, `1.0` = identical).
    pub min_ms_ssim: Option<f64>,
    /// Maximum allowed GMSD edge distortion (`0.0` = identical).
    pub max_gmsd: Option<f64>,
    /// Maximum allowed mean CIEDE2000 `ΔE00` across the image.
    pub max_mean_delta_e: Option<f64>,
    /// Maximum allowed 95th-percentile CIEDE2000 `ΔE00`.
    pub max_p95_delta_e: Option<f64>,
    /// Maximum allowed peak single-pixel CIEDE2000 `ΔE00`.
    pub max_peak_delta_e: Option<f64>,
    /// Maximum allowed count of clustered regression regions.
    pub max_clustered_regions: Option<usize>,
}

impl Default for VisualDiffThresholds {
    fn default() -> Self {
        Self::ci_default()
    }
}

impl VisualDiffThresholds {
    /// Strict near-lossless pixel-parity gate (for deterministic rasterizer golden tests).
    pub fn strict_pixel_parity() -> Self {
        Self {
            min_psnr_db: Some(50.0),
            max_mse: Some(0.65),
            max_mae: Some(0.1),
            max_raw_diff_percent: Some(0.05),
            max_aa_filtered_diff_percent: Some(0.0),
            min_ssim: Some(0.999),
            min_ms_ssim: Some(0.999),
            max_gmsd: Some(0.005),
            max_mean_delta_e: Some(0.05),
            max_p95_delta_e: Some(0.1),
            max_peak_delta_e: Some(2.0),
            max_clustered_regions: Some(0),
        }
    }

    /// Balanced CI default gate for rendered HWP/HWPX document visual regression suites.
    pub fn ci_default() -> Self {
        Self {
            min_psnr_db: Some(38.0),
            max_mse: None,
            max_mae: None,
            max_raw_diff_percent: Some(1.0),
            max_aa_filtered_diff_percent: Some(0.25),
            min_ssim: Some(0.985),
            min_ms_ssim: Some(0.985),
            max_gmsd: Some(0.04),
            max_mean_delta_e: Some(0.5),
            max_p95_delta_e: Some(2.0),
            max_peak_delta_e: None,
            max_clustered_regions: None,
        }
    }

    /// Subpixel/anti-aliasing tolerant gate (ignores 1px LCD/AA edge variance, catches solid defects).
    pub fn subpixel_tolerant() -> Self {
        Self {
            min_psnr_db: Some(32.0),
            max_mse: None,
            max_mae: None,
            max_raw_diff_percent: Some(3.0),
            max_aa_filtered_diff_percent: Some(0.5),
            min_ssim: Some(0.97),
            min_ms_ssim: Some(0.975),
            max_gmsd: Some(0.06),
            max_mean_delta_e: Some(1.0),
            max_p95_delta_e: Some(3.0),
            max_peak_delta_e: None,
            max_clustered_regions: None,
        }
    }

    /// Cross-platform font hinting / fallback tolerant gate (e.g. Linux Noto vs macOS AppleSDGothicNeo).
    pub fn cross_platform_font_tolerant() -> Self {
        Self {
            min_psnr_db: Some(26.0),
            max_mse: None,
            max_mae: None,
            max_raw_diff_percent: Some(8.0),
            max_aa_filtered_diff_percent: Some(2.5),
            min_ssim: Some(0.93),
            min_ms_ssim: Some(0.95),
            max_gmsd: None,
            max_mean_delta_e: Some(2.5),
            max_p95_delta_e: Some(8.0),
            max_peak_delta_e: None,
            max_clustered_regions: None,
        }
    }
}

/// Complete master configuration for [`VisualDiffProEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualDiffConfig {
    pub thresholds: VisualDiffThresholds,
    pub ssim: SsimConfig,
    pub yiq: YiqPixelmatchConfig,
    pub ciede2000_weights: Ciede2000Weights,
    pub region_cluster: RegionClusterConfig,
    pub layout_diff: LayoutStructDiffConfig,
    pub dimension_policy: DimensionMismatchPolicy,
    /// Opaque RGB8 backdrop used across PSNR/MSE/MAE, CIEDE2000, SSIM, and YIQ compositing.
    pub backdrop: [u8; 3],
    /// Which diagnostic RGBA outputs to render when calling `compare_with_diagnostics`.
    pub diagnostic_outputs: Vec<DiagnosticImageKind>,
    pub diagnostic_options: DiagnosticRenderOptions,
    /// Optional rectangular pixel regions excluded from perceptual metrics & clustering.
    #[serde(default)]
    pub ignore_rects: Vec<PixelRect>,
    /// Compute Xue et al. (2014) GMSD sharpness metric alongside SSIM / MS-SSIM.
    pub compute_gmsd: bool,
    /// Compute global mean CIE L*a*b* color drift summary.
    pub compute_global_color_drift: bool,
    /// Spatial expansion padding (in px) when correlating pixel [`DiffRegion`]s to layout boxes.
    pub region_correlation_pad_px: f64,
}

impl Default for VisualDiffConfig {
    fn default() -> Self {
        Self {
            thresholds: VisualDiffThresholds::ci_default(),
            ssim: SsimConfig::default(),
            yiq: YiqPixelmatchConfig::default(),
            ciede2000_weights: Ciede2000Weights::STANDARD,
            region_cluster: RegionClusterConfig::default(),
            layout_diff: LayoutStructDiffConfig::default(),
            dimension_policy: DimensionMismatchPolicy::Error,
            backdrop: [255, 255, 255],
            diagnostic_outputs: DiagnosticImageKind::ALL.to_vec(),
            diagnostic_options: DiagnosticRenderOptions::default(),
            ignore_rects: Vec::new(),
            compute_gmsd: true,
            compute_global_color_drift: true,
            region_correlation_pad_px: 4.0,
        }
    }
}

impl VisualDiffConfig {
    pub fn strict() -> Self {
        Self {
            thresholds: VisualDiffThresholds::strict_pixel_parity(),
            yiq: YiqPixelmatchConfig::strict(),
            ..Self::default()
        }
    }

    pub fn subpixel_tolerant() -> Self {
        Self {
            thresholds: VisualDiffThresholds::subpixel_tolerant(),
            yiq: YiqPixelmatchConfig::font_tolerant(),
            ..Self::default()
        }
    }

    pub fn with_thresholds(mut self, thresholds: VisualDiffThresholds) -> Self {
        self.thresholds = thresholds;
        self
    }

    pub fn with_dimension_policy(mut self, policy: DimensionMismatchPolicy) -> Self {
        self.dimension_policy = policy;
        self
    }

    pub fn with_ignore_rect(mut self, rect: PixelRect) -> Self {
        self.ignore_rects.push(rect);
        self
    }

    pub fn with_diagnostic_outputs(mut self, outputs: Vec<DiagnosticImageKind>) -> Self {
        self.diagnostic_outputs = outputs;
        self
    }
}

/// Evaluation outcome of a single regression gate threshold check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateCheckResult {
    pub metric: String,
    pub comparator: String,
    #[serde(with = "serde_psnr_db")]
    pub actual: f64,
    pub threshold: f64,
    pub passed: bool,
}

/// Overall PASS / FAIL verdict against configured [`VisualDiffThresholds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum DiffVerdict {
    Pass,
    Fail { failed_gates: usize },
}

impl DiffVerdict {
    #[inline]
    pub const fn is_pass(self) -> bool {
        matches!(self, Self::Pass)
    }

    #[inline]
    pub const fn is_fail(self) -> bool {
        !self.is_pass()
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail { .. } => "FAIL",
        }
    }

    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::Pass => "통과 (PASS)",
            Self::Fail { .. } => "실패 (FAIL)",
        }
    }
}

/// Serde helper allowing `f64::INFINITY` (exact match PSNR) to round-trip cleanly as JSON `null`.
mod serde_psnr_db {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(val: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        if val.is_finite() {
            serializer.serialize_f64(*val)
        } else {
            serializer.serialize_none()
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        let opt = Option::<f64>::deserialize(deserializer)?;
        Ok(opt.unwrap_or(f64::INFINITY))
    }
}

/// Complete perceptual & structural regression report produced by [`VisualDiffProEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerceptualDiffReport {
    pub width: u32,
    pub height: u32,
    pub total_pixels: usize,
    pub evaluated_pixels: usize,
    pub masked_pixels: usize,
    pub dimensions_adapted: bool,
    /// Peak Signal-to-Noise Ratio in dB (`f64::INFINITY` when `mse == 0.0`).
    #[serde(with = "serde_psnr_db")]
    pub psnr_db: f64,
    /// Mean Squared Error across RGB channels (`0.0..=65025.0`).
    pub mse: f64,
    /// Root Mean Squared Error across RGB channels (`0.0..=255.0`).
    pub rmse: f64,
    /// Mean Absolute Error across RGB channels (`0.0..=255.0`).
    pub mae: f64,
    /// Maximum single-channel absolute delta (`0..=255`).
    pub max_channel_diff: u8,
    /// Count of pixels exceeding YIQ threshold (including 1px AA shifts).
    pub raw_diff_pixels: usize,
    /// Percentage (`0.0..=100.0`) of evaluated pixels exceeding YIQ threshold before AA filtering.
    pub raw_diff_percent: f64,
    /// Count of pixels classified as 1px anti-aliasing edge shifts.
    pub aa_pixels: usize,
    /// Percentage (`0.0..=100.0`) of evaluated pixels classified as anti-aliasing edge shifts.
    pub aa_percent: f64,
    /// Count of real regression pixels after excluding 1px AA edge transitions.
    pub aa_filtered_diff_pixels: usize,
    /// Percentage (`0.0..=100.0`) of evaluated pixels differing after AA filtering.
    pub aa_filtered_diff_percent: f64,
    /// Single-scale Wang-Bovik SSIM (`1.0` = identical).
    pub ssim: f64,
    pub ssim_luminance: f64,
    pub ssim_contrast: f64,
    pub ssim_structure: f64,
    pub min_local_ssim: f64,
    /// 5-Scale Multi-Scale SSIM (`1.0` = identical).
    pub ms_ssim: f64,
    pub ms_ssim_scales_evaluated: usize,
    pub ms_ssim_scales: Vec<MsSsimScaleMetrics>,
    /// Xue et al. (2014) GMSD (`0.0` = identical edge structure).
    pub gmsd: f64,
    pub gms_mean: f64,
    /// Mean CIEDE2000 `ΔE00` across evaluated pixels.
    pub mean_delta_e: f64,
    /// Median CIEDE2000 `ΔE00`.
    pub median_delta_e: f64,
    /// 95th-percentile CIEDE2000 `ΔE00`.
    pub p95_delta_e: f64,
    /// 99th-percentile CIEDE2000 `ΔE00`.
    pub p99_delta_e: f64,
    /// Peak single-pixel CIEDE2000 `ΔE00`.
    pub max_delta_e: f64,
    pub max_delta_e_location: Option<(u32, u32)>,
    pub delta_e_histogram: DeltaEHistogram,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_color_drift: Option<ColorDriftSummary>,
    /// Top-K worst clustered diff regions sorted by composite perceptual severity.
    pub regions: Vec<DiffRegion>,
    /// Optional structural layout-box diff report explaining *why* pixels differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_diff: Option<LayoutStructDiffReport>,
    /// Spatial correlations linking visual [`DiffRegion`]s to structural layout root causes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub region_correlations: Vec<RegionRootCauseCorrelation>,
    /// Final PASS / FAIL verdict against [`VisualDiffThresholds`].
    pub verdict: DiffVerdict,
    /// Individual gate check outcomes.
    pub gate_checks: Vec<GateCheckResult>,
    /// Deterministic 64-bit FNV-1a hash of the reference RGBA buffer.
    pub reference_hash: u64,
    /// Deterministic 64-bit FNV-1a hash of the candidate RGBA buffer.
    pub candidate_hash: u64,
}

impl PerceptualDiffReport {
    /// Format a concise English summary line suitable for CI logs and test failure messages.
    pub fn summary_en(&self) -> String {
        let psnr_str = if self.psnr_db.is_infinite() {
            "INF".to_string()
        } else {
            format!("{:.2}dB", self.psnr_db)
        };
        format!(
            "[{}] {}x{} | SSIM={:.5} MS-SSIM={:.5} PSNR={} | raw={:.3}% aa_filt={:.3}% (aa={:.3}%) | dE00 mean={:.3} p95={:.3} max={:.2} | regions={}",
            self.verdict.label_en(),
            self.width,
            self.height,
            self.ssim,
            self.ms_ssim,
            psnr_str,
            self.raw_diff_percent,
            self.aa_filtered_diff_percent,
            self.aa_percent,
            self.mean_delta_e,
            self.p95_delta_e,
            self.max_delta_e,
            self.regions.len()
        )
    }

    /// Format a concise Korean (`한국어`) summary line.
    pub fn summary_ko(&self) -> String {
        let psnr_str = if self.psnr_db.is_infinite() {
            "무한대".to_string()
        } else {
            format!("{:.2}dB", self.psnr_db)
        };
        format!(
            "[{}] {}x{} | SSIM={:.5} MS-SSIM={:.5} PSNR={} | 원본차이={:.3}% AA제외={:.3}% (AA={:.3}%) | dE00 평균={:.3} p95={:.3} 최대={:.2} | 영역={}개",
            self.verdict.label_ko(),
            self.width,
            self.height,
            self.ssim,
            self.ms_ssim,
            psnr_str,
            self.raw_diff_percent,
            self.aa_filtered_diff_percent,
            self.aa_percent,
            self.mean_delta_e,
            self.p95_delta_e,
            self.max_delta_e,
            self.regions.len()
        )
    }

    /// Render a GitHub-Flavored Markdown table summarizing all perceptual & gate metrics.
    pub fn to_markdown_table(&self) -> String {
        let psnr_str = if self.psnr_db.is_infinite() {
            "∞ dB".to_string()
        } else {
            format!("{:.2} dB", self.psnr_db)
        };
        let mut md = String::new();
        md.push_str(&format!(
            "### Visual Regression Report — **{}**\n\n",
            self.verdict.label_en()
        ));
        md.push_str("| Metric | Value |\n|---|---|\n");
        md.push_str(&format!(
            "| Resolution | {} × {} ({} px) |\n",
            self.width, self.height, self.evaluated_pixels
        ));
        md.push_str(&format!(
            "| PSNR / MSE / MAE | {} / {:.4} / {:.4} |\n",
            psnr_str, self.mse, self.mae
        ));
        md.push_str(&format!(
            "| Raw Diff % | {:.4}% ({} px) |\n",
            self.raw_diff_percent, self.raw_diff_pixels
        ));
        md.push_str(&format!(
            "| AA-Filtered Diff % | {:.4}% ({} px; AA={} px) |\n",
            self.aa_filtered_diff_percent, self.aa_filtered_diff_pixels, self.aa_pixels
        ));
        md.push_str(&format!(
            "| SSIM (l / c / s) | {:.5} ({:.4} / {:.4} / {:.4}) |\n",
            self.ssim, self.ssim_luminance, self.ssim_contrast, self.ssim_structure
        ));
        md.push_str(&format!(
            "| 5-Scale MS-SSIM | {:.5} ({} scales) |\n",
            self.ms_ssim, self.ms_ssim_scales_evaluated
        ));
        md.push_str(&format!(
            "| CIEDE2000 ΔE00 (mean / p95 / max) | {:.3} / {:.3} / {:.2} |\n",
            self.mean_delta_e, self.p95_delta_e, self.max_delta_e
        ));
        md.push_str(&format!("| GMSD | {:.5} |\n", self.gmsd));
        md.push_str(&format!("| Clustered Regions | {} |\n", self.regions.len()));
        if let Some(ref layout) = self.layout_diff
            && layout.has_diffs()
        {
            md.push_str("\n#### Structural Root Causes\n\n");
            md.push_str(&layout.format_bilingual_summary());
        }
        md
    }

    /// Serialize this report to pretty-printed JSON (`serde_json`).
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Complete output bundle containing the [`PerceptualDiffReport`], rendered diagnostic RGBA
/// images, and full-resolution per-pixel maps.
#[derive(Debug, Clone)]
pub struct VisualDiffBundle {
    pub report: PerceptualDiffReport,
    pub diagnostics: Vec<DiagnosticRgbaImage>,
    pub ssim_map: Vec<f32>,
    pub ssim_error_map: Vec<f32>,
    pub delta_e_map: Vec<f32>,
    pub classification_map: Vec<PixelDiffClass>,
}

impl VisualDiffBundle {
    /// Look up a rendered diagnostic RGBA image by [`DiagnosticImageKind`].
    pub fn diagnostic(&self, kind: DiagnosticImageKind) -> Option<&DiagnosticRgbaImage> {
        self.diagnostics.iter().find(|d| d.kind == kind)
    }
}

/// Aggregate multi-page regression report produced by [`VisualDiffProEngine::compare_document_pages`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiPageVisualDiffReport {
    pub reference_page_count: usize,
    pub candidate_page_count: usize,
    pub pages_compared: usize,
    pub page_count_delta: isize,
    pub overall_verdict: DiffVerdict,
    pub worst_page_index: Option<usize>,
    pub min_ssim: f64,
    pub min_ms_ssim: f64,
    pub max_aa_filtered_diff_percent: f64,
    pub max_p95_delta_e: f64,
    pub max_peak_delta_e: f64,
    pub total_regions: usize,
    pub pages: Vec<PerceptualDiffReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_layout_diff: Option<LayoutStructDiffReport>,
}

impl MultiPageVisualDiffReport {
    pub fn summary_en(&self) -> String {
        format!(
            "[{}] pages {} -> {} (compared {}) | worst_ssim={:.5} worst_ms_ssim={:.5} max_aa_filt={:.3}% max_p95_dE={:.3} total_regions={}",
            self.overall_verdict.label_en(),
            self.reference_page_count,
            self.candidate_page_count,
            self.pages_compared,
            self.min_ssim,
            self.min_ms_ssim,
            self.max_aa_filtered_diff_percent,
            self.max_p95_delta_e,
            self.total_regions
        )
    }

    pub fn summary_ko(&self) -> String {
        format!(
            "[{}] 페이지 {} -> {} ({}쪽 비교) | 최저SSIM={:.5} 최저MS-SSIM={:.5} 최대AA제외={:.3}% 최대p95_dE={:.3} 총영역={}개",
            self.overall_verdict.label_ko(),
            self.reference_page_count,
            self.candidate_page_count,
            self.pages_compared,
            self.min_ssim,
            self.min_ms_ssim,
            self.max_aa_filtered_diff_percent,
            self.max_p95_delta_e,
            self.total_regions
        )
    }
}

// ============================================================================
// Internal Helpers: Dimension Adaptation, Ignore Masks, Error Metrics & Gates
// ============================================================================

type AlignedImagePair<'a> = (u32, u32, Cow<'a, [u8]>, Cow<'a, [u8]>, bool);

/// Adapt reference and candidate RGBA buffers to identical dimensions per [`DimensionMismatchPolicy`].
fn align_image_dimensions<'a>(
    reference: DiffImageRef<'a>,
    candidate: DiffImageRef<'a>,
    policy: DimensionMismatchPolicy,
) -> Result<AlignedImagePair<'a>, VisualDiffError> {
    if reference.width == candidate.width && reference.height == candidate.height {
        return Ok((
            reference.width,
            reference.height,
            Cow::Borrowed(reference.rgba),
            Cow::Borrowed(candidate.rgba),
            false,
        ));
    }

    match policy {
        DimensionMismatchPolicy::Error => Err(VisualDiffError::DimensionMismatch {
            ref_w: reference.width,
            ref_h: reference.height,
            cand_w: candidate.width,
            cand_h: candidate.height,
        }),
        DimensionMismatchPolicy::PadToUnion { fill } => {
            let w = reference.width.max(candidate.width);
            let h = reference.height.max(candidate.height);
            let pixels =
                (w as usize)
                    .checked_mul(h as usize)
                    .ok_or(VisualDiffError::InvalidDimensions {
                        width: w,
                        height: h,
                    })?;
            if pixels > MAX_VISUAL_DIFF_PIXELS {
                return Err(VisualDiffError::ImageTooLarge { pixels });
            }
            let pad = |img: DiffImageRef<'_>| -> Vec<u8> {
                let mut out = Vec::with_capacity(pixels * 4);
                for _ in 0..pixels {
                    out.extend_from_slice(&fill);
                }
                for row in 0..(img.height as usize) {
                    let src_off = row * img.width as usize * 4;
                    let dst_off = row * w as usize * 4;
                    let row_bytes = img.width as usize * 4;
                    out[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&img.rgba[src_off..src_off + row_bytes]);
                }
                out
            };
            Ok((
                w,
                h,
                Cow::Owned(pad(reference)),
                Cow::Owned(pad(candidate)),
                true,
            ))
        }
        DimensionMismatchPolicy::CropToIntersection => {
            let w = reference.width.min(candidate.width);
            let h = reference.height.min(candidate.height);
            if w == 0 || h == 0 {
                return Err(VisualDiffError::InvalidDimensions {
                    width: w,
                    height: h,
                });
            }
            let crop = |img: DiffImageRef<'_>| -> Vec<u8> {
                let mut out = vec![0u8; w as usize * h as usize * 4];
                let row_bytes = w as usize * 4;
                for row in 0..(h as usize) {
                    let src_off = row * img.width as usize * 4;
                    let dst_off = row * row_bytes;
                    out[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&img.rgba[src_off..src_off + row_bytes]);
                }
                out
            };
            Ok((
                w,
                h,
                Cow::Owned(crop(reference)),
                Cow::Owned(crop(candidate)),
                true,
            ))
        }
    }
}

/// Rasterize configured [`PixelRect`] ignore masks into a flat `width * height` boolean mask.
fn build_ignore_mask(width: u32, height: u32, rects: &[PixelRect]) -> (Option<Vec<bool>>, usize) {
    if rects.is_empty() {
        return (None, 0);
    }
    let n = width as usize * height as usize;
    let mut mask = vec![false; n];
    let mut count = 0usize;

    for r in rects {
        if r.width == 0 || r.height == 0 || r.x >= width || r.y >= height {
            continue;
        }
        let x1 = r.x.saturating_add(r.width).min(width);
        let y1 = r.y.saturating_add(r.height).min(height);
        for y in r.y..y1 {
            let row_off = y as usize * width as usize;
            for x in r.x..x1 {
                let idx = row_off + x as usize;
                if !mask[idx] {
                    mask[idx] = true;
                    count += 1;
                }
            }
        }
    }

    if count == 0 {
        (None, 0)
    } else {
        (Some(mask), count)
    }
}

/// Basic pixel-error metrics `(psnr_db, mse, rmse, mae, max_channel_diff)` over RGB composited
/// against `backdrop`, respecting optional `ignore_mask`.
fn compute_basic_error_metrics(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    backdrop: [u8; 3],
    ignore_mask: Option<&[bool]>,
) -> (f64, f64, f64, f64, u8, usize) {
    let n = width as usize * height as usize;
    let mut eval_px = 0usize;
    let mut sum_sq = 0.0f64;
    let mut sum_abs = 0.0f64;
    let mut max_ch = 0u8;

    for idx in 0..n {
        if let Some(mask) = ignore_mask
            && mask[idx]
        {
            continue;
        }
        eval_px += 1;
        let off = idx * 4;
        let pa = [
            rgba_a[off],
            rgba_a[off + 1],
            rgba_a[off + 2],
            rgba_a[off + 3],
        ];
        let pb = [
            rgba_b[off],
            rgba_b[off + 1],
            rgba_b[off + 2],
            rgba_b[off + 3],
        ];
        if pa == pb {
            continue;
        }
        let ca = composite_rgba_over_backdrop(pa, backdrop);
        let cb = composite_rgba_over_backdrop(pb, backdrop);
        let dr = ca[0].abs_diff(cb[0]);
        let dg = ca[1].abs_diff(cb[1]);
        let db = ca[2].abs_diff(cb[2]);
        let da = pa[3].abs_diff(pb[3]);
        max_ch = max_ch.max(dr).max(dg).max(db).max(da);

        let fdr = f64::from(dr);
        let fdg = f64::from(dg);
        let fdb = f64::from(db);
        sum_sq += fdr * fdr + fdg * fdg + fdb * fdb;
        sum_abs += fdr + fdg + fdb;
    }

    if eval_px == 0 {
        return (f64::INFINITY, 0.0, 0.0, 0.0, 0, 0);
    }

    let channel_samples = eval_px as f64 * 3.0;
    let mse = sum_sq / channel_samples;
    let rmse = mse.sqrt();
    let mae = sum_abs / channel_samples;
    let psnr = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * ((255.0 * 255.0) / mse).log10()
    };

    (psnr, mse, rmse, mae, max_ch, eval_px)
}

/// Apply `ignore_mask` to a working copy of `rgba_b` (replacing masked pixels with `rgba_a`)
/// so SSIM, MS-SSIM, and GMSD treat ignored rectangles as identical without seam artifacts.
fn apply_mask_for_structural<'a>(
    rgba_a: &[u8],
    rgba_b: &'a [u8],
    ignore_mask: Option<&[bool]>,
) -> Cow<'a, [u8]> {
    let Some(mask) = ignore_mask else {
        return Cow::Borrowed(rgba_b);
    };
    let mut patched = rgba_b.to_vec();
    for (idx, &ignored) in mask.iter().enumerate() {
        if ignored {
            let off = idx * 4;
            if off + 4 <= patched.len() && off + 4 <= rgba_a.len() {
                patched[off..off + 4].copy_from_slice(&rgba_a[off..off + 4]);
            }
        }
    }
    Cow::Owned(patched)
}

/// Evaluate all configured pass/fail gates against a computed report's metrics.
fn evaluate_gates(
    report: &PerceptualDiffReport,
    thresholds: &VisualDiffThresholds,
) -> (DiffVerdict, Vec<GateCheckResult>) {
    let mut checks = Vec::new();
    fn push_min(
        checks: &mut Vec<GateCheckResult>,
        metric: &str,
        actual: f64,
        min_thr: Option<f64>,
    ) {
        if let Some(t) = min_thr {
            checks.push(GateCheckResult {
                metric: metric.to_string(),
                comparator: ">=".to_string(),
                actual,
                threshold: t,
                passed: actual >= t,
            });
        }
    }
    fn push_max(
        checks: &mut Vec<GateCheckResult>,
        metric: &str,
        actual: f64,
        max_thr: Option<f64>,
    ) {
        if let Some(t) = max_thr {
            checks.push(GateCheckResult {
                metric: metric.to_string(),
                comparator: "<=".to_string(),
                actual,
                threshold: t,
                passed: actual <= t,
            });
        }
    }

    push_min(
        &mut checks,
        "psnrDb",
        report.psnr_db,
        thresholds.min_psnr_db,
    );
    push_max(&mut checks, "mse", report.mse, thresholds.max_mse);
    push_max(&mut checks, "mae", report.mae, thresholds.max_mae);
    push_max(
        &mut checks,
        "rawDiffPercent",
        report.raw_diff_percent,
        thresholds.max_raw_diff_percent,
    );
    push_max(
        &mut checks,
        "aaFilteredDiffPercent",
        report.aa_filtered_diff_percent,
        thresholds.max_aa_filtered_diff_percent,
    );
    push_min(&mut checks, "ssim", report.ssim, thresholds.min_ssim);
    push_min(
        &mut checks,
        "msSsim",
        report.ms_ssim,
        thresholds.min_ms_ssim,
    );
    push_max(&mut checks, "gmsd", report.gmsd, thresholds.max_gmsd);
    push_max(
        &mut checks,
        "meanDeltaE",
        report.mean_delta_e,
        thresholds.max_mean_delta_e,
    );
    push_max(
        &mut checks,
        "p95DeltaE",
        report.p95_delta_e,
        thresholds.max_p95_delta_e,
    );
    push_max(
        &mut checks,
        "maxDeltaE",
        report.max_delta_e,
        thresholds.max_peak_delta_e,
    );
    if let Some(max_reg) = thresholds.max_clustered_regions {
        checks.push(GateCheckResult {
            metric: "clusteredRegions".to_string(),
            comparator: "<=".to_string(),
            actual: report.regions.len() as f64,
            threshold: max_reg as f64,
            passed: report.regions.len() <= max_reg,
        });
    }

    let failed = checks.iter().filter(|c| !c.passed).count();
    let verdict = if failed == 0 {
        DiffVerdict::Pass
    } else {
        DiffVerdict::Fail {
            failed_gates: failed,
        }
    };
    (verdict, checks)
}

// ============================================================================
// Master VisualDiffProEngine
// ============================================================================

/// High-level perceptual & structural visual regression engine.
#[derive(Debug, Clone)]
pub struct VisualDiffProEngine {
    config: VisualDiffConfig,
}

impl Default for VisualDiffProEngine {
    fn default() -> Self {
        Self::with_default_config()
    }
}

impl VisualDiffProEngine {
    /// Construct an engine with a custom [`VisualDiffConfig`].
    pub fn new(config: VisualDiffConfig) -> Self {
        Self { config }
    }

    /// Construct an engine with balanced CI default settings.
    pub fn with_default_config() -> Self {
        Self {
            config: VisualDiffConfig::default(),
        }
    }

    #[inline]
    pub fn config(&self) -> &VisualDiffConfig {
        &self.config
    }

    #[inline]
    pub fn config_mut(&mut self) -> &mut VisualDiffConfig {
        &mut self.config
    }

    /// Internal unified pipeline computing metrics, clustered regions, optional structural layout
    /// diff correlation, and optional diagnostic RGBA images.
    fn run_pipeline(
        &self,
        reference: DiffImageRef<'_>,
        candidate: DiffImageRef<'_>,
        layout_pair: Option<(&LayoutPageSnapshot, &LayoutPageSnapshot)>,
        render_diagnostics: bool,
    ) -> Result<VisualDiffBundle, VisualDiffError> {
        let (w, h, ref_buf, cand_buf, dimensions_adapted) =
            align_image_dimensions(reference, candidate, self.config.dimension_policy)?;
        let total_pixels = w as usize * h as usize;
        let reference_hash = fnv1a_64(&ref_buf);
        let candidate_hash = fnv1a_64(&cand_buf);

        let (ignore_mask_vec, masked_pixels) = build_ignore_mask(w, h, &self.config.ignore_rects);
        let ignore_mask = ignore_mask_vec.as_deref();

        // 1. Basic pixel error metrics (PSNR, MSE, RMSE, MAE, max channel diff)
        let (psnr_db, mse, rmse, mae, max_channel_diff, evaluated_pixels) =
            compute_basic_error_metrics(
                &ref_buf,
                &cand_buf,
                w,
                h,
                self.config.backdrop,
                ignore_mask,
            );

        // 2. YIQ anti-aliasing-aware pixelmatch
        let mut yiq_cfg = self.config.yiq.clone();
        yiq_cfg.backdrop = self.config.backdrop;
        let yiq_res = compute_yiq_pixelmatch(&ref_buf, &cand_buf, w, h, &yiq_cfg, ignore_mask);

        // 3. Exact Sharma-Wu-Dalal CIEDE2000 ΔE00 per-pixel map & percentiles
        let de_res = compute_ciede2000_map(
            &ref_buf,
            &cand_buf,
            w,
            h,
            self.config.backdrop,
            self.config.ciede2000_weights,
            ignore_mask,
        );

        // 4. Exact Wang-Bovik SSIM & 5-Scale MS-SSIM (+ optional GMSD)
        let cand_for_struct = apply_mask_for_structural(&ref_buf, &cand_buf, ignore_mask);
        let mut ssim_cfg = self.config.ssim.clone();
        ssim_cfg.backdrop = self.config.backdrop;
        let ms_res = compute_ms_ssim_rgba8(&ref_buf, &cand_for_struct, w, h, &ssim_cfg);

        let gmsd_res = if self.config.compute_gmsd {
            compute_gmsd_rgba8(&ref_buf, &cand_for_struct, w, h, self.config.backdrop)
        } else {
            GmsdResult::PERFECT
        };

        // 5. Global color drift summary
        let global_color_drift = if self.config.compute_global_color_drift {
            Some(compute_global_color_drift(
                &ref_buf,
                &cand_for_struct,
                w,
                h,
                self.config.backdrop,
            ))
        } else {
            None
        };

        // 6. 8-connected Union-Find diff-region clustering & dilation box merging
        let cluster_input = ClusterDiffInput {
            width: w,
            height: h,
            classification_map: Some(&yiq_res.classification_map),
            delta_e_map: &de_res.delta_e_map,
            ssim_map: if ms_res.ssim_map.is_empty() {
                None
            } else {
                Some(&ms_res.ssim_map)
            },
        };
        let regions = cluster_diff_regions(&cluster_input, &self.config.region_cluster);

        // 7. Optional structural layout-box diff & region correlation
        let (layout_diff, region_correlations) = if let Some((ref_l, cand_l)) = layout_pair {
            let lrep = diff_layout_pages(ref_l, cand_l, &self.config.layout_diff);
            let corr = correlate_regions_with_layout_diffs(
                &regions,
                &lrep,
                self.config.region_correlation_pad_px,
            );
            (Some(lrep), corr)
        } else {
            (None, Vec::new())
        };

        // 8. Assemble report & evaluate PASS/FAIL gates
        let mut report = PerceptualDiffReport {
            width: w,
            height: h,
            total_pixels,
            evaluated_pixels,
            masked_pixels,
            dimensions_adapted,
            psnr_db,
            mse,
            rmse,
            mae,
            max_channel_diff,
            raw_diff_pixels: yiq_res.raw_diff_pixels,
            raw_diff_percent: yiq_res.raw_diff_percent,
            aa_pixels: yiq_res.aa_pixels,
            aa_percent: yiq_res.aa_percent,
            aa_filtered_diff_pixels: yiq_res.aa_filtered_diff_pixels,
            aa_filtered_diff_percent: yiq_res.aa_filtered_diff_percent,
            ssim: ms_res.scale1_ssim.ssim,
            ssim_luminance: ms_res.scale1_ssim.luminance,
            ssim_contrast: ms_res.scale1_ssim.contrast,
            ssim_structure: ms_res.scale1_ssim.structure,
            min_local_ssim: ms_res.scale1_ssim.min_ssim,
            ms_ssim: ms_res.ms_ssim,
            ms_ssim_scales_evaluated: ms_res.scales_evaluated,
            ms_ssim_scales: ms_res.scales,
            gmsd: gmsd_res.gmsd,
            gms_mean: gmsd_res.gms_mean,
            mean_delta_e: de_res.mean_delta_e,
            median_delta_e: de_res.median_delta_e,
            p95_delta_e: de_res.p95_delta_e,
            p99_delta_e: de_res.p99_delta_e,
            max_delta_e: de_res.max_delta_e,
            max_delta_e_location: de_res.max_location,
            delta_e_histogram: de_res.histogram,
            global_color_drift,
            regions,
            layout_diff,
            region_correlations,
            verdict: DiffVerdict::Pass,
            gate_checks: Vec::new(),
            reference_hash,
            candidate_hash,
        };

        let (verdict, gate_checks) = evaluate_gates(&report, &self.config.thresholds);
        report.verdict = verdict;
        report.gate_checks = gate_checks;

        // 9. Optional 4-mode diagnostic RGBA outputs
        let diagnostics = if render_diagnostics && !self.config.diagnostic_outputs.is_empty() {
            let mut diag_opts = self.config.diagnostic_options.clone();
            diag_opts.backdrop = self.config.backdrop;
            let diag_input = DiagnosticRenderInput {
                width: w,
                height: h,
                reference_rgba: &ref_buf,
                candidate_rgba: &cand_buf,
                delta_e_map: &de_res.delta_e_map,
                ssim_error_map: if ms_res.error_map.is_empty() {
                    None
                } else {
                    Some(&ms_res.error_map)
                },
                classification_map: Some(&yiq_res.classification_map),
                regions: &report.regions,
            };
            render_diagnostic_suite(&self.config.diagnostic_outputs, &diag_input, &diag_opts)
        } else {
            Vec::new()
        };

        Ok(VisualDiffBundle {
            report,
            diagnostics,
            ssim_map: ms_res.ssim_map,
            ssim_error_map: ms_res.error_map,
            delta_e_map: de_res.delta_e_map,
            classification_map: yiq_res.classification_map,
        })
    }

    /// Compare two RGBA8 images and return the full [`PerceptualDiffReport`].
    pub fn compare_rgba(
        &self,
        reference: DiffImageRef<'_>,
        candidate: DiffImageRef<'_>,
    ) -> Result<PerceptualDiffReport, VisualDiffError> {
        Ok(self.run_pipeline(reference, candidate, None, false)?.report)
    }

    /// Compare two RGBA8 images and render all configured diagnostic RGBA outputs.
    pub fn compare_with_diagnostics(
        &self,
        reference: DiffImageRef<'_>,
        candidate: DiffImageRef<'_>,
    ) -> Result<VisualDiffBundle, VisualDiffError> {
        self.run_pipeline(reference, candidate, None, true)
    }

    /// Compare two hwp2x `png_pro` [`RasterSurface`]s directly.
    pub fn compare_surfaces(
        &self,
        reference: &RasterSurface,
        candidate: &RasterSurface,
    ) -> Result<PerceptualDiffReport, VisualDiffError> {
        let ref_img = DiffImageOwned::from_raster_surface(reference)?;
        let cand_img = DiffImageOwned::from_raster_surface(candidate)?;
        self.compare_rgba(ref_img.as_diff_ref(), cand_img.as_diff_ref())
    }

    /// Compare two hwp2x `png_pro` [`RasterSurface`]s and render diagnostic RGBA images.
    pub fn compare_surfaces_with_diagnostics(
        &self,
        reference: &RasterSurface,
        candidate: &RasterSurface,
    ) -> Result<VisualDiffBundle, VisualDiffError> {
        let ref_img = DiffImageOwned::from_raster_surface(reference)?;
        let cand_img = DiffImageOwned::from_raster_surface(candidate)?;
        self.compare_with_diagnostics(ref_img.as_diff_ref(), cand_img.as_diff_ref())
    }

    /// Decode two RFC 2083 PNG byte streams via `png_pro` and run full perceptual + diagnostic diff.
    pub fn compare_png_bytes(
        &self,
        reference_png: &[u8],
        candidate_png: &[u8],
    ) -> Result<VisualDiffBundle, VisualDiffError> {
        let ref_img = DiffImageOwned::from_png_bytes(reference_png)?;
        let cand_img = DiffImageOwned::from_png_bytes(candidate_png)?;
        self.compare_with_diagnostics(ref_img.as_diff_ref(), cand_img.as_diff_ref())
    }

    /// Compare two RGBA8 images together with their [`LayoutPageSnapshot`] trees so every visual
    /// diff region is correlated with bilingual EN/KO structural root causes.
    pub fn compare_with_layout(
        &self,
        reference: DiffImageRef<'_>,
        candidate: DiffImageRef<'_>,
        ref_layout: &LayoutPageSnapshot,
        cand_layout: &LayoutPageSnapshot,
    ) -> Result<VisualDiffBundle, VisualDiffError> {
        self.run_pipeline(reference, candidate, Some((ref_layout, cand_layout)), true)
    }

    /// Compare multi-page rendered documents page-by-page, flagging any page-count delta and
    /// identifying the worst regressing page.
    pub fn compare_document_pages(
        &self,
        reference_pages: &[DiffImageRef<'_>],
        candidate_pages: &[DiffImageRef<'_>],
        ref_doc: Option<&LayoutDocumentSnapshot>,
        cand_doc: Option<&LayoutDocumentSnapshot>,
    ) -> Result<MultiPageVisualDiffReport, VisualDiffError> {
        if reference_pages.is_empty() && candidate_pages.is_empty() {
            return Err(VisualDiffError::EmptyDocument);
        }

        let ref_n = reference_pages.len();
        let cand_n = candidate_pages.len();
        let common = ref_n.min(cand_n);
        let page_count_delta = cand_n as isize - ref_n as isize;

        let mut page_reports = Vec::with_capacity(common);
        let mut min_ssim = 1.0f64;
        let mut min_ms_ssim = 1.0f64;
        let mut max_aa_filt = 0.0f64;
        let mut max_p95_de = 0.0f64;
        let mut max_peak_de = 0.0f64;
        let mut total_regions = 0usize;
        let mut worst_page: Option<usize> = None;
        let mut failed_pages = 0usize;

        for idx in 0..common {
            let layout_pair = match (ref_doc, cand_doc) {
                (Some(rd), Some(cd)) => match (rd.pages.get(idx), cd.pages.get(idx)) {
                    (Some(rp), Some(cp)) => Some((rp, cp)),
                    _ => None,
                },
                _ => None,
            };
            let bundle = self.run_pipeline(
                reference_pages[idx],
                candidate_pages[idx],
                layout_pair,
                false,
            )?;
            let rep = bundle.report;
            if rep.ms_ssim < min_ms_ssim || worst_page.is_none() {
                min_ms_ssim = rep.ms_ssim;
                worst_page = Some(idx);
            }
            min_ssim = min_ssim.min(rep.ssim);
            max_aa_filt = max_aa_filt.max(rep.aa_filtered_diff_percent);
            max_p95_de = max_p95_de.max(rep.p95_delta_e);
            max_peak_de = max_peak_de.max(rep.max_delta_e);
            total_regions += rep.regions.len();
            if rep.verdict.is_fail() {
                failed_pages += 1;
            }
            page_reports.push(rep);
        }

        let document_layout_diff = match (ref_doc, cand_doc) {
            (Some(rd), Some(cd)) => Some(diff_layout_documents(rd, cd, &self.config.layout_diff)),
            _ => None,
        };

        let failed_total = failed_pages + usize::from(page_count_delta != 0);
        let overall_verdict = if failed_total == 0 {
            DiffVerdict::Pass
        } else {
            DiffVerdict::Fail {
                failed_gates: failed_total,
            }
        };

        Ok(MultiPageVisualDiffReport {
            reference_page_count: ref_n,
            candidate_page_count: cand_n,
            pages_compared: common,
            page_count_delta,
            overall_verdict,
            worst_page_index: worst_page,
            min_ssim,
            min_ms_ssim,
            max_aa_filtered_diff_percent: max_aa_filt,
            max_p95_delta_e: max_p95_de,
            max_peak_delta_e: max_peak_de,
            total_regions,
            pages: page_reports,
            document_layout_diff,
        })
    }
}
