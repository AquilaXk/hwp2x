//! Clean-room print & monochrome halftoning suite.
//!
//! Provides:
//! - **Ordered Bayer** dithering (`2×2`, `4×4`, `8×8`) with unbiased rank-centered thresholds
//! - **Clustered-Dot** rotated amplitude-modulated screens with classic CMYK press angles
//!   (`C = 15°`, `M = 75°`, `Y = 0°`, `K = 45°`) and area-calibrated uniform-CDF spot functions
//! - **Error-Diffusion** kernels (`FloydSteinberg`, `Atkinson`, `JarvisJudiceNinke`, `Stucki`,
//!   `SierraLite`) with optional serpentine scanning
//! - **Blue-Noise Void-and-Cluster** (Ulichney 1993) toroidal threshold mask generator (pure Rust,
//!   deterministic PRNG, 100% WASM-safe)

use crate::model::color::Cmyk;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Classic ISO/offset CMYK halftone screen angle for Cyan (15°).
pub const CMYK_ANGLE_CYAN_DEG: f64 = 15.0;
/// Classic ISO/offset CMYK halftone screen angle for Magenta (75°).
pub const CMYK_ANGLE_MAGENTA_DEG: f64 = 75.0;
/// Classic ISO/offset CMYK halftone screen angle for Yellow (0°).
pub const CMYK_ANGLE_YELLOW_DEG: f64 = 0.0;
/// Classic ISO/offset CMYK halftone screen angle for Black/Key (45°).
pub const CMYK_ANGLE_BLACK_DEG: f64 = 45.0;

/// Ordered Bayer threshold matrix size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BayerOrder {
    Order2x2,
    Order4x4,
    #[default]
    Order8x8,
}

impl BayerOrder {
    #[inline]
    pub const fn side(self) -> usize {
        match self {
            Self::Order2x2 => 2,
            Self::Order4x4 => 4,
            Self::Order8x8 => 8,
        }
    }

    #[inline]
    pub const fn rank_table(self) -> &'static [u8] {
        match self {
            Self::Order2x2 => &BAYER_2X2,
            Self::Order4x4 => &BAYER_4X4,
            Self::Order8x8 => &BAYER_8X8,
        }
    }
}

const fn bayer_rank_at(x: usize, y: usize, bits: usize) -> u8 {
    let mut v = 0u8;
    let mut bit = 0;
    while bit < bits {
        let bx = (x >> bit) & 1;
        let by = (y >> bit) & 1;
        let q = match (bx, by) {
            (0, 0) => 0,
            (1, 0) => 2,
            (0, 1) => 3,
            _ => 1,
        };
        v = (v << 2) | q;
        bit += 1;
    }
    v
}

const fn build_bayer_2x2() -> [u8; 4] {
    let mut out = [0u8; 4];
    let mut y = 0;
    while y < 2 {
        let mut x = 0;
        while x < 2 {
            out[y * 2 + x] = bayer_rank_at(x, y, 1);
            x += 1;
        }
        y += 1;
    }
    out
}

const fn build_bayer_4x4() -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut y = 0;
    while y < 4 {
        let mut x = 0;
        while x < 4 {
            out[y * 4 + x] = bayer_rank_at(x, y, 2);
            x += 1;
        }
        y += 1;
    }
    out
}

const fn build_bayer_8x8() -> [u8; 64] {
    let mut out = [0u8; 64];
    let mut y = 0;
    while y < 8 {
        let mut x = 0;
        while x < 8 {
            out[y * 8 + x] = bayer_rank_at(x, y, 3);
            x += 1;
        }
        y += 1;
    }
    out
}

/// Exact 2×2 Bayer rank matrix (`0..4`).
pub const BAYER_2X2: [u8; 4] = build_bayer_2x2();
/// Exact 4×4 Bayer rank matrix (`0..16`).
pub const BAYER_4X4: [u8; 16] = build_bayer_4x4();
/// Exact 8×8 Bayer rank matrix (`0..64`).
pub const BAYER_8X8: [u8; 64] = build_bayer_8x8();

/// Apply ordered Bayer dithering to an 8-bit grayscale buffer (`width * height`).
///
/// Returns a binary buffer with pixel values `0` (black) or `255` (white).
pub fn halftone_bayer(gray: &[u8], width: usize, height: usize, order: BayerOrder) -> Vec<u8> {
    let side = order.side();
    let table = order.rank_table();
    let denom = (side * side) as f64;
    let total = width.saturating_mul(height).min(gray.len());
    let mut out = vec![0u8; total];

    for y in 0..height {
        let ty = (y % side) * side;
        let row_off = y * width;
        for x in 0..width {
            let idx = row_off + x;
            if idx >= total {
                break;
            }
            let level = f64::from(gray[idx]) / 255.0;
            let threshold = (f64::from(table[ty + (x % side)]) + 0.5) / denom;
            out[idx] = if level > threshold { 255 } else { 0 };
        }
    }
    out
}

// ── Clustered-Dot Halftone Screening ────────────────────────────────────────

/// Area-calibrated spot function used inside each rotated clustered-dot halftone cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SpotFunction {
    /// Classic offset diamond/Euclidean spot (exact uniform CDF across all tone levels).
    #[default]
    Euclidean,
    /// Area-calibrated circular dot (exact circle-in-square intersection CDF).
    Round,
    /// Linear ruling screen (exact uniform CDF).
    Line,
}

impl SpotFunction {
    /// Evaluate normalized threshold in `[0.0, 1.0]` for cell coordinates `(u, v)` in `[-1.0, 1.0]^2`.
    ///
    /// All three spot functions are analytically area-calibrated so that the fraction of
    /// `[-1, 1]^2` with `threshold < p` equals `p` for every `p in [0, 1]`.
    #[inline]
    pub fn threshold(self, u: f64, v: f64) -> f64 {
        match self {
            Self::Euclidean => {
                let s = u.abs() + v.abs();
                if s <= 1.0 {
                    0.5 * s * s
                } else {
                    let comp = (2.0 - s).max(0.0);
                    1.0 - 0.5 * comp * comp
                }
            }
            Self::Round => {
                let r2 = u * u + v * v;
                if r2 <= 1.0 {
                    (PI * 0.25 * r2).clamp(0.0, 1.0)
                } else {
                    let r = r2.sqrt();
                    let inv_r = (1.0 / r).clamp(-1.0, 1.0);
                    let excess = r2 * inv_r.acos() - (r2 - 1.0).max(0.0).sqrt();
                    ((PI * r2 - 4.0 * excess) * 0.25).clamp(0.0, 1.0)
                }
            }
            Self::Line => v.abs().clamp(0.0, 1.0),
        }
    }
}

/// Configuration for a rotated amplitude-modulated clustered-dot screen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClusteredDotConfig {
    /// Screen ruling in lines per inch (LPI), e.g., `60.0`..`175.0`.
    pub frequency_lpi: f64,
    /// Output raster resolution in dots per inch (DPI), e.g., `300.0` or `600.0`.
    pub dpi: f64,
    /// Screen rotation angle in degrees (e.g., `45.0` for monochrome / black plate).
    pub angle_deg: f64,
    /// Spot geometry within each cell.
    pub spot_fn: SpotFunction,
}

impl Default for ClusteredDotConfig {
    fn default() -> Self {
        Self {
            frequency_lpi: 45.0,
            dpi: 300.0,
            angle_deg: CMYK_ANGLE_BLACK_DEG,
            spot_fn: SpotFunction::Euclidean,
        }
    }
}

/// Standard 4-plate CMYK halftone screen angles (degrees) minimizing rosette moiré.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CmykScreenAngles {
    pub cyan_deg: f64,
    pub magenta_deg: f64,
    pub yellow_deg: f64,
    pub black_deg: f64,
}

impl CmykScreenAngles {
    /// Classic offset print angles: C = 15°, M = 75°, Y = 0°, K = 45°.
    pub const fn classic() -> Self {
        Self {
            cyan_deg: CMYK_ANGLE_CYAN_DEG,
            magenta_deg: CMYK_ANGLE_MAGENTA_DEG,
            yellow_deg: CMYK_ANGLE_YELLOW_DEG,
            black_deg: CMYK_ANGLE_BLACK_DEG,
        }
    }
}

impl Default for CmykScreenAngles {
    fn default() -> Self {
        Self::classic()
    }
}

/// Four binary (`0` = no ink, `255` = ink dot) clustered-dot CMYK separation plates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmykHalftonePlates {
    pub width: usize,
    pub height: usize,
    pub cyan: Vec<u8>,
    pub magenta: Vec<u8>,
    pub yellow: Vec<u8>,
    pub black: Vec<u8>,
}

/// Build an area-calibrated, rank-ordered supercell threshold tile for axis-aligned screens
/// (`0°`/`90°`/`180°`/`270°`), breaking discrete pixel-lattice iso-contour ties evenly across
/// multiple halftone cells so tone coverage remains accurate at every ink level.
fn build_axis_aligned_supercell(
    cell_px: f64,
    spot_fn: SpotFunction,
    transposed: bool,
) -> (usize, Vec<f64>) {
    // Choose 2..=4 cells per side minimizing integer period error while keeping tile compact.
    let mut best_k = 2usize;
    let mut best_err = f64::INFINITY;
    for k in 2..=4usize {
        let span = (k as f64) * cell_px;
        if span > 64.0 && k > 2 {
            break;
        }
        let err = (span - span.round()).abs();
        if err < best_err - 1e-9 {
            best_err = err;
            best_k = k;
        }
    }
    let side = ((best_k as f64) * cell_px).round().clamp(4.0, 64.0) as usize;
    let inv_cell = (best_k as f64) / (side as f64);

    // 4×4 Bayer sub-cell tie-break order so neighboring dots grow evenly across the supercell.
    const CELL_ORDER: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

    let n = side * side;
    let mut entries: Vec<(f64, u8, f64, usize)> = Vec::with_capacity(n);
    for py in 0..side {
        for px in 0..side {
            let (u_raw, v_raw) = if transposed {
                ((py as f64 + 0.5) * inv_cell, (px as f64 + 0.5) * inv_cell)
            } else {
                ((px as f64 + 0.5) * inv_cell, (py as f64 + 0.5) * inv_cell)
            };
            let cx = (u_raw.floor() as usize) & 3;
            let cy = (v_raw.floor() as usize) & 3;
            let u = (u_raw - u_raw.floor()) * 2.0 - 1.0;
            let v = (v_raw - v_raw.floor()) * 2.0 - 1.0;
            let spot = spot_fn.threshold(u, v);
            let cell_rank = CELL_ORDER[cy * 4 + cx];
            let angle = v.atan2(u);
            entries.push((spot, cell_rank, angle, py * side + px));
        }
    }

    entries.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.total_cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });

    let mut thresholds = vec![0.0; n];
    let inv_n = 1.0 / (n as f64);
    for (rank, &(_, _, _, idx)) in entries.iter().enumerate() {
        thresholds[idx] = (rank as f64 + 0.5) * inv_n;
    }
    (side, thresholds)
}

/// Apply clustered-dot rotated screening to an 8-bit grayscale buffer (`0 = black`, `255 = white`).
pub fn halftone_clustered_dot(
    gray: &[u8],
    width: usize,
    height: usize,
    config: ClusteredDotConfig,
) -> Vec<u8> {
    let total = width.saturating_mul(height).min(gray.len());
    let mut out = vec![0u8; total];
    let cell_px = (config.dpi / config.frequency_lpi.max(1e-3)).max(2.0);
    let inv_cell = 1.0 / cell_px;
    let rad = config.angle_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let supercell = if sin_a.abs() < 1e-6 || cos_a.abs() < 1e-6 {
        Some(build_axis_aligned_supercell(
            cell_px,
            config.spot_fn,
            cos_a.abs() < 1e-6,
        ))
    } else {
        None
    };

    for y in 0..height {
        let fy = y as f64 + 0.5;
        let row_off = y * width;
        for x in 0..width {
            let idx = row_off + x;
            if idx >= total {
                break;
            }
            let gray_val = gray[idx];
            if gray_val == 0 {
                out[idx] = 0;
                continue;
            }
            if gray_val == 255 {
                out[idx] = 255;
                continue;
            }
            let threshold = if let Some((side, ref tile)) = supercell {
                tile[(y % side) * side + (x % side)]
            } else {
                let fx = x as f64 + 0.5;
                let u_raw = (fx * cos_a + fy * sin_a) * inv_cell;
                let v_raw = (-fx * sin_a + fy * cos_a) * inv_cell;
                let u = (u_raw - u_raw.floor()) * 2.0 - 1.0;
                let v = (v_raw - v_raw.floor()) * 2.0 - 1.0;
                config.spot_fn.threshold(u, v)
            };
            let level = f64::from(gray_val) / 255.0;
            out[idx] = if level > threshold { 255 } else { 0 };
        }
    }
    out
}

/// Screen a CMYK buffer into 4 binary ink plates using classic rotated screen angles (`15°/75°/0°/45°`).
///
/// Output plate pixels are `255` where ink is deposited and `0` where paper remains bare.
pub fn halftone_cmyk_clustered_dot(
    cmyk: &[Cmyk],
    width: usize,
    height: usize,
    frequency_lpi: f64,
    dpi: f64,
    angles: CmykScreenAngles,
    spot_fn: SpotFunction,
) -> CmykHalftonePlates {
    let total = width.saturating_mul(height).min(cmyk.len());
    let screen_plate = |extract: fn(Cmyk) -> f64, angle_deg: f64| -> Vec<u8> {
        let mut plate = vec![0u8; total];
        let cell_px = (dpi / frequency_lpi.max(1e-3)).max(2.0);
        let inv_cell = 1.0 / cell_px;
        let rad = angle_deg.to_radians();
        let cos_a = rad.cos();
        let sin_a = rad.sin();
        let supercell = if sin_a.abs() < 1e-6 || cos_a.abs() < 1e-6 {
            Some(build_axis_aligned_supercell(
                cell_px,
                spot_fn,
                cos_a.abs() < 1e-6,
            ))
        } else {
            None
        };
        for y in 0..height {
            let fy = y as f64 + 0.5;
            let row_off = y * width;
            for x in 0..width {
                let idx = row_off + x;
                if idx >= total {
                    break;
                }
                let ink = extract(cmyk[idx]).clamp(0.0, 1.0);
                if ink <= 1e-12 {
                    plate[idx] = 0;
                    continue;
                }
                if ink >= 1.0 - 1e-12 {
                    plate[idx] = 255;
                    continue;
                }
                let threshold = if let Some((side, ref tile)) = supercell {
                    tile[(y % side) * side + (x % side)]
                } else {
                    let fx = x as f64 + 0.5;
                    let u_raw = (fx * cos_a + fy * sin_a) * inv_cell;
                    let v_raw = (-fx * sin_a + fy * cos_a) * inv_cell;
                    let u = (u_raw - u_raw.floor()) * 2.0 - 1.0;
                    let v = (v_raw - v_raw.floor()) * 2.0 - 1.0;
                    spot_fn.threshold(u, v)
                };
                plate[idx] = if ink > threshold { 255 } else { 0 };
            }
        }
        plate
    };

    CmykHalftonePlates {
        width,
        height,
        cyan: screen_plate(|c| c.c, angles.cyan_deg),
        magenta: screen_plate(|c| c.m, angles.magenta_deg),
        yellow: screen_plate(|c| c.y, angles.yellow_deg),
        black: screen_plate(|c| c.k, angles.black_deg),
    }
}

// ── Error-Diffusion Halftoning Suite ────────────────────────────────────────

/// Error-diffusion halftoning kernel family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ErrorDiffusionKernel {
    /// Floyd-Steinberg (1976), 4 taps, divisor 16 (100% error conservation).
    #[default]
    FloydSteinberg,
    /// Bill Atkinson (Apple HyperScan / MacPaint), 6 taps, divisor 8 (75% error diffusion for crisp contrast).
    Atkinson,
    /// Jarvis, Judice & Ninke (1976), 12 taps across 3 rows, divisor 48 (100% error conservation).
    JarvisJudiceNinke,
    /// Peter Stucki (1981), 12 taps across 3 rows, divisor 42 (100% error conservation).
    Stucki,
    /// Frankie Sierra Lite (Sierra-2-4A), 3 taps, divisor 4 (100% error conservation).
    SierraLite,
}

impl ErrorDiffusionKernel {
    fn taps(self) -> (&'static [(isize, isize, f32)], f32) {
        const FS: &[(isize, isize, f32)] = &[(1, 0, 7.0), (-1, 1, 3.0), (0, 1, 5.0), (1, 1, 1.0)];
        const ATK: &[(isize, isize, f32)] = &[
            (1, 0, 1.0),
            (2, 0, 1.0),
            (-1, 1, 1.0),
            (0, 1, 1.0),
            (1, 1, 1.0),
            (0, 2, 1.0),
        ];
        const JJN: &[(isize, isize, f32)] = &[
            (1, 0, 7.0),
            (2, 0, 5.0),
            (-2, 1, 3.0),
            (-1, 1, 5.0),
            (0, 1, 7.0),
            (1, 1, 5.0),
            (2, 1, 3.0),
            (-2, 2, 1.0),
            (-1, 2, 3.0),
            (0, 2, 5.0),
            (1, 2, 3.0),
            (2, 2, 1.0),
        ];
        const STUCKI: &[(isize, isize, f32)] = &[
            (1, 0, 8.0),
            (2, 0, 4.0),
            (-2, 1, 2.0),
            (-1, 1, 4.0),
            (0, 1, 8.0),
            (1, 1, 4.0),
            (2, 1, 2.0),
            (-2, 2, 1.0),
            (-1, 2, 2.0),
            (0, 2, 4.0),
            (1, 2, 2.0),
            (2, 2, 1.0),
        ];
        const SIERRA_LITE: &[(isize, isize, f32)] = &[(1, 0, 2.0), (-1, 1, 1.0), (0, 1, 1.0)];

        match self {
            Self::FloydSteinberg => (FS, 1.0 / 16.0),
            Self::Atkinson => (ATK, 1.0 / 8.0),
            Self::JarvisJudiceNinke => (JJN, 1.0 / 48.0),
            Self::Stucki => (STUCKI, 1.0 / 42.0),
            Self::SierraLite => (SIERRA_LITE, 1.0 / 4.0),
        }
    }
}

/// Apply error-diffusion halftoning to an 8-bit grayscale buffer (`width * height`).
///
/// Set `serpentine = true` to alternate left-to-right and right-to-left scanlines, eliminating
/// directional worm artifacts.
pub fn halftone_error_diffusion(
    gray: &[u8],
    width: usize,
    height: usize,
    kernel: ErrorDiffusionKernel,
    serpentine: bool,
) -> Vec<u8> {
    let total = width.saturating_mul(height).min(gray.len());
    if width == 0 || height == 0 || total == 0 {
        return Vec::new();
    }

    let mut work: Vec<f32> = gray[..total].iter().map(|&v| f32::from(v)).collect();
    let mut out = vec![0u8; total];
    let (taps, inv_div) = kernel.taps();

    let w_isize = width as isize;
    let h_isize = height as isize;

    for y in 0..height {
        let rev = serpentine && (y & 1) == 1;
        let dir: isize = if rev { -1 } else { 1 };
        for step in 0..width {
            let x = if rev { width - 1 - step } else { step };
            let idx = y * width + x;
            if idx >= total {
                continue;
            }
            let old = work[idx];
            let new_val = if old >= 127.5 { 255.0 } else { 0.0 };
            out[idx] = new_val as u8;
            let err = (old - new_val) * inv_div;

            for &(dx, dy, weight) in taps {
                let nx = x as isize + dx * dir;
                let ny = y as isize + dy;
                if nx >= 0 && nx < w_isize && ny >= 0 && ny < h_isize {
                    let nidx = ny as usize * width + nx as usize;
                    if nidx < total {
                        work[nidx] += err * weight;
                    }
                }
            }
        }
    }
    out
}

// ── Blue-Noise Void-and-Cluster Threshold Mask Generator (Ulichney 1993) ────

/// Tileable toroidal Blue-Noise threshold mask generated via Ulichney's Void-and-Cluster algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueNoiseMask {
    size: usize,
    /// Unique bijective rank in `0..(size * size)` for every tile pixel.
    ranks: Vec<u16>,
    /// Pre-scaled 8-bit threshold preview (`0..=255`).
    thresholds: Vec<u8>,
}

impl BlueNoiseMask {
    /// Generate a deterministic toroidal `size × size` blue-noise threshold mask (`size` clamped to `4..=64`).
    pub fn generate(size: usize, seed: u64) -> Self {
        let size = size.clamp(4, 64);
        let n = size * size;
        let sigma = 1.5_f64;
        let two_sigma2 = 2.0 * sigma * sigma;

        // Precompute toroidal Gaussian kernel.
        let mut kernel = vec![0.0f64; n];
        let mut kernel_sum = 0.0f64;
        for dy in 0..size {
            let td_y = dy.min(size - dy) as f64;
            for dx in 0..size {
                let td_x = dx.min(size - dx) as f64;
                let w = (-(td_x * td_x + td_y * td_y) / two_sigma2).exp();
                kernel[dy * size + dx] = w;
                kernel_sum += w;
            }
        }

        // Phase 0: Seed initial ~10% white-noise binary pattern deterministically.
        let ones_count = (n / 10).clamp(1, n / 2);
        let mut pattern = vec![0u8; n];
        let mut energy = vec![0.0f64; n];
        let mut rng = SplitMix64::new(seed);
        let mut placed = 0usize;
        while placed < ones_count {
            let idx = (rng.next_u64() as usize) % n;
            if pattern[idx] == 0 {
                pattern[idx] = 1;
                add_kernel_energy(&mut energy, &kernel, size, idx, 1.0);
                placed += 1;
            }
        }

        // Relax initial binary pattern by swapping tightest cluster with largest void.
        for _ in 0..(2 * n) {
            let cluster = find_tightest_cluster(&pattern, &energy);
            pattern[cluster] = 0;
            add_kernel_energy(&mut energy, &kernel, size, cluster, -1.0);

            let void_px = find_largest_void(&pattern, &energy);
            pattern[void_px] = 1;
            add_kernel_energy(&mut energy, &kernel, size, void_px, 1.0);

            if void_px == cluster {
                break;
            }
        }

        let proto_pattern = pattern.clone();
        let proto_energy = energy.clone();
        let mut ranks = vec![0u16; n];

        // Phase 1: Iteratively remove tightest cluster of initial prototype -> ranks (ones_count - 1)..=0.
        let mut p1_pat = proto_pattern.clone();
        let mut p1_energy = proto_energy.clone();
        for rank in (0..ones_count).rev() {
            let cluster = find_tightest_cluster(&p1_pat, &p1_energy);
            p1_pat[cluster] = 0;
            add_kernel_energy(&mut p1_energy, &kernel, size, cluster, -1.0);
            ranks[cluster] = rank as u16;
        }

        // Phase 2: Iteratively fill largest void up to half density -> ranks ones_count..(n/2).
        let half = n / 2;
        let mut p2_pat = proto_pattern;
        let mut p2_energy = proto_energy;
        for rank in ones_count..half {
            let void_px = find_largest_void(&p2_pat, &p2_energy);
            p2_pat[void_px] = 1;
            add_kernel_energy(&mut p2_energy, &kernel, size, void_px, 1.0);
            ranks[void_px] = rank as u16;
        }

        // Phase 3: Invert logic (tightest cluster of remaining 0s) -> ranks (n/2)..n.
        let mut inv_energy: Vec<f64> = p2_energy.iter().map(|&e| kernel_sum - e).collect();
        for rank in half..n {
            let cluster_of_zeros = find_tightest_zero_cluster(&p2_pat, &inv_energy);
            p2_pat[cluster_of_zeros] = 1;
            add_kernel_energy(&mut inv_energy, &kernel, size, cluster_of_zeros, -1.0);
            ranks[cluster_of_zeros] = rank as u16;
        }

        let max_rank = (n - 1).max(1) as u64;
        let thresholds = ranks
            .iter()
            .map(|&r| ((u64::from(r) * 255 + max_rank / 2) / max_rank) as u8)
            .collect();

        Self {
            size,
            ranks,
            thresholds,
        }
    }

    #[inline]
    pub const fn size(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn ranks(&self) -> &[u16] {
        &self.ranks
    }

    #[inline]
    pub fn thresholds(&self) -> &[u8] {
        &self.thresholds
    }

    /// Tile this blue-noise threshold mask over an 8-bit grayscale image (`width * height`).
    pub fn halftone(&self, gray: &[u8], width: usize, height: usize) -> Vec<u8> {
        let total = width.saturating_mul(height).min(gray.len());
        let mut out = vec![0u8; total];
        let denom = (self.size * self.size) as f64;

        for y in 0..height {
            let ty = (y % self.size) * self.size;
            let row_off = y * width;
            for x in 0..width {
                let idx = row_off + x;
                if idx >= total {
                    break;
                }
                let level = f64::from(gray[idx]) / 255.0;
                let threshold = (f64::from(self.ranks[ty + (x % self.size)]) + 0.5) / denom;
                out[idx] = if level > threshold { 255 } else { 0 };
            }
        }
        out
    }
}

fn add_kernel_energy(energy: &mut [f64], kernel: &[f64], size: usize, idx: usize, sign: f64) {
    let px = idx % size;
    let py = idx / size;
    for y in 0..size {
        let dy = if y >= py { y - py } else { y + size - py };
        let k_row = dy * size;
        let e_row = y * size;
        for x in 0..size {
            let dx = if x >= px { x - px } else { x + size - px };
            energy[e_row + x] += sign * kernel[k_row + dx];
        }
    }
}

fn find_tightest_cluster(pattern: &[u8], energy: &[f64]) -> usize {
    let mut best_idx = 0usize;
    let mut best_val = f64::NEG_INFINITY;
    for (i, (&p, &e)) in pattern.iter().zip(energy.iter()).enumerate() {
        if p == 1 && e > best_val {
            best_val = e;
            best_idx = i;
        }
    }
    best_idx
}

fn find_largest_void(pattern: &[u8], energy: &[f64]) -> usize {
    let mut best_idx = 0usize;
    let mut best_val = f64::INFINITY;
    for (i, (&p, &e)) in pattern.iter().zip(energy.iter()).enumerate() {
        if p == 0 && e < best_val {
            best_val = e;
            best_idx = i;
        }
    }
    best_idx
}

fn find_tightest_zero_cluster(pattern: &[u8], inv_energy: &[f64]) -> usize {
    let mut best_idx = 0usize;
    let mut best_val = f64::NEG_INFINITY;
    for (i, (&p, &e)) in pattern.iter().zip(inv_energy.iter()).enumerate() {
        if p == 0 && e > best_val {
            best_val = e;
            best_idx = i;
        }
    }
    best_idx
}

/// Deterministic 64-bit SplitMix PRNG (100% WASM-safe, zero external crates).
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

// ── Utilities & Unified Dispatcher ──────────────────────────────────────────

/// Convert a straight `RGBA8` buffer into Rec. 709 8-bit grayscale luma.
pub fn rgba8_to_luma(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len() / 4);
    for px in rgba.as_chunks::<4>().0 {
        let luma =
            0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]);
        out.push(luma.round().clamp(0.0, 255.0) as u8);
    }
    out
}

/// High-level halftoning method selector.
#[derive(Debug, Clone, PartialEq)]
pub enum HalftoneMethod {
    Bayer(BayerOrder),
    ClusteredDot(ClusteredDotConfig),
    ErrorDiffusion {
        kernel: ErrorDiffusionKernel,
        serpentine: bool,
    },
    BlueNoise {
        mask_size: usize,
        seed: u64,
    },
}

/// Dispatch any [`HalftoneMethod`] on an 8-bit grayscale buffer (`width * height`).
pub fn halftone_grayscale(
    gray: &[u8],
    width: usize,
    height: usize,
    method: &HalftoneMethod,
) -> Vec<u8> {
    match method {
        HalftoneMethod::Bayer(order) => halftone_bayer(gray, width, height, *order),
        HalftoneMethod::ClusteredDot(cfg) => halftone_clustered_dot(gray, width, height, *cfg),
        HalftoneMethod::ErrorDiffusion { kernel, serpentine } => {
            halftone_error_diffusion(gray, width, height, *kernel, *serpentine)
        }
        HalftoneMethod::BlueNoise { mask_size, seed } => {
            BlueNoiseMask::generate(*mask_size, *seed).halftone(gray, width, height)
        }
    }
}
