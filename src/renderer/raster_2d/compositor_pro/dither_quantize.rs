//! Linear16 → sRGB8 Banding-Free Dithering Engine & Perceptual CIE Lab Palette Quantizer.
//!
//! Provides:
//! - Triangular Probability Density Function (**TPDF**) zero-mean noise dithering
//! - Deterministic **64×64 Void-and-Cluster Blue-Noise** mask generation & dithering
//! - Ordered **Bayer 4×4 / 8×8** matrix dithering
//! - Serpentine **Floyd-Steinberg**, **Atkinson**, **Stucki**, and **Jarvis-Judice-Ninke**
//!   error-diffusion dithering
//! - Exact **CIE L\*a\*b\*** color conversions with **CIE76** and **CIEDE2000** perceptual distance
//! - **Xiaolin Wu** (3D variance-minimizing) and **Perceptual Lab Median-Cut** optimal 256-color
//!   palette quantizers with palette-space dithering and quality metrics.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.

use std::f32::consts::PI as PI_F32;
use std::sync::OnceLock;

use crate::paint::raster_pro::RgbaImage;
use crate::renderer::raster_2d::compositor::pack_premul;

use super::linear_blend16::{
    global_luts, linear16_to_srgb16_fast, srgb_u8_to_linear16, unpremultiply_u16,
};
use super::{CompositorError, CompositorResult, LinearSurface16};

// ============================================================================
// Dithering Configuration & Deterministic Spatial PRNG / TPDF Noise
// ============================================================================

/// Dithering algorithm for quantizing 16-bit linear-light surfaces to 8-bit sRGB or indexed palettes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DitherMethod {
    /// Nearest-level rounding without dithering.
    None,
    /// Ordered 4×4 Bayer threshold matrix.
    OrderedBayer4x4,
    /// Ordered 8×8 Bayer threshold matrix.
    OrderedBayer8x8,
    /// Triangular Probability Density Function (TPDF) noise in `[-1.0, +1.0]` LSB (zero mean,
    /// decorrelated quantization error).
    #[default]
    Tpdf,
    /// Deterministic tileable 64×64 Void-and-Cluster Blue-Noise threshold mask.
    BlueNoise64,
    /// Serpentine Floyd-Steinberg error diffusion (`[7, 3, 5, 1] / 16`).
    FloydSteinberg,
    /// Serpentine Atkinson error diffusion (`6/8` energy preservation for crisp documents).
    Atkinson,
    /// Serpentine Stucki 3-row error diffusion (`/ 42`).
    Stucki,
    /// Serpentine Jarvis-Judice-Ninke 3-row error diffusion (`/ 48`).
    JarvisJudiceNinke,
}

/// Parameters controlling Linear16 → sRGB8 / palette dithering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DitherConfig {
    /// Selected dithering algorithm.
    pub method: DitherMethod,
    /// Deterministic seed for spatial TPDF / Blue-Noise phase offset.
    pub seed: u64,
    /// Noise amplitude multiplier (typically `1.0`; `0.0` disables noise).
    pub strength: f32,
    /// Alternate scanline direction on odd rows for error-diffusion methods (eliminates worms).
    pub serpentine: bool,
    /// Apply dithering to the alpha channel as well as RGB channels.
    pub dither_alpha: bool,
    /// Use independent spatial phases per RGB channel (reduces chromatic correlation on TPDF/BlueNoise).
    pub decorrelate_channels: bool,
}

impl Default for DitherConfig {
    fn default() -> Self {
        Self {
            method: DitherMethod::Tpdf,
            seed: 0x9E37_79B9_7F4A_7C15,
            strength: 1.0,
            serpentine: true,
            dither_alpha: false,
            decorrelate_channels: true,
        }
    }
}

impl DitherConfig {
    pub fn none() -> Self {
        Self {
            method: DitherMethod::None,
            ..Self::default()
        }
    }

    pub fn tpdf(seed: u64) -> Self {
        Self {
            method: DitherMethod::Tpdf,
            seed,
            ..Self::default()
        }
    }

    pub fn blue_noise() -> Self {
        Self {
            method: DitherMethod::BlueNoise64,
            ..Self::default()
        }
    }

    pub fn floyd_steinberg() -> Self {
        Self {
            method: DitherMethod::FloydSteinberg,
            ..Self::default()
        }
    }

    pub fn atkinson() -> Self {
        Self {
            method: DitherMethod::Atkinson,
            ..Self::default()
        }
    }

    pub fn stucki() -> Self {
        Self {
            method: DitherMethod::Stucki,
            ..Self::default()
        }
    }
}

/// Deterministic SplitMix64 mixer (zero `unsafe`, 100% portable across native and `wasm32`).
#[inline(always)]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Compute a well-avalanching deterministic 64-bit spatial hash for `(x, y, channel, seed)`.
#[inline(always)]
const fn spatial_hash64(x: u32, y: u32, channel: u32, seed: u64) -> u64 {
    let key = (x as u64).wrapping_mul(0xD1B5_4A32_D192_ED03)
        ^ (y as u64).wrapping_mul(0x94D0_49BB_1331_11EB)
        ^ (channel as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ seed;
    splitmix64(key)
}

/// Generate a deterministic Triangular Probability Density Function (**TPDF**) dither sample
/// in `[-1.0, +1.0]` with exact theoretical mean `0.0` and variance `1/6`.
///
/// Computed as `u1 + u2 - 1.0` where `u1, u2` are independent uniform `[0.0, 1.0)` draws from
/// a 64-bit spatial hash of `(x, y, channel, seed)`.
#[inline]
pub fn tpdf_noise(x: u32, y: u32, channel: u32, seed: u64) -> f32 {
    const INV_24: f32 = 1.0 / 16_777_216.0;
    let h = spatial_hash64(x, y, channel, seed);
    let u1 = ((h & 0x00FF_FFFF) as u32) as f32 * INV_24;
    let u2 = (((h >> 32) & 0x00FF_FFFF) as u32) as f32 * INV_24;
    u1 + u2 - 1.0
}

/// Standard 4×4 Bayer ordered dither matrix (`0..16`).
const BAYER_4X4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// Compute normalized zero-mean 4×4 Bayer threshold in `(-0.5, +0.5)`.
#[inline(always)]
fn bayer4_centered(x: u32, y: u32) -> f32 {
    let rank = BAYER_4X4[(y & 3) as usize][(x & 3) as usize];
    (f32::from(rank) + 0.5) * (1.0 / 16.0) - 0.5
}

/// Recursive 8×8 Bayer threshold in `(-0.5, +0.5)` derived from `BAYER_4X4`.
#[inline(always)]
fn bayer8_centered(x: u32, y: u32) -> f32 {
    let sub = BAYER_4X4[((y >> 1) & 3) as usize][((x >> 1) & 3) as usize];
    let quad = ((y & 1) << 1) | ((x ^ y) & 1);
    let rank = u32::from(sub) * 4 + quad;
    (rank as f32 + 0.5) * (1.0 / 64.0) - 0.5
}

// ============================================================================
// Deterministic 64×64 Void-and-Cluster Blue-Noise Mask
// ============================================================================

/// Tileable 64×64 deterministic Blue-Noise threshold rank matrix generated cleanly via
/// Robert Ulichney's (1993) Void-and-Cluster algorithm with a toroidal Gaussian energy kernel.
#[derive(Debug, Clone)]
pub struct BlueNoiseMask64 {
    /// Row-major rank matrix containing an exact permutation of `0..4096`.
    ranks: Box<[u16; Self::LEN]>,
}

impl BlueNoiseMask64 {
    /// Tile width and height (`64`).
    pub const SIZE: usize = 64;
    /// Total number of rank entries (`4096`).
    pub const LEN: usize = Self::SIZE * Self::SIZE;

    /// Read the integer blue-noise rank (`0..4096`) at wrapped coordinates `(x, y)`.
    #[inline(always)]
    pub fn rank_at(&self, x: u32, y: u32) -> u16 {
        let xi = (x as usize) & (Self::SIZE - 1);
        let yi = (y as usize) & (Self::SIZE - 1);
        self.ranks[yi * Self::SIZE + xi]
    }

    /// Read the normalized threshold in `(0.0, 1.0)` at wrapped coordinates `(x, y)`.
    #[inline(always)]
    pub fn normalized_at(&self, x: u32, y: u32) -> f32 {
        (f32::from(self.rank_at(x, y)) + 0.5) * (1.0 / Self::LEN as f32)
    }

    /// Read the exact zero-mean centered threshold in `(-0.5, +0.5)` at `(x, y)`.
    #[inline(always)]
    pub fn centered_at(&self, x: u32, y: u32) -> f32 {
        self.normalized_at(x, y) - 0.5
    }

    /// Access the raw 4096-entry rank slice.
    #[inline]
    pub fn ranks(&self) -> &[u16] {
        &self.ranks[..]
    }

    /// Verify that the mask is an exact bijection (permutation) of `0..4096`.
    pub fn is_valid_permutation(&self) -> bool {
        let mut seen = [false; Self::LEN];
        for &r in self.ranks.iter() {
            let idx = usize::from(r);
            if idx >= Self::LEN || seen[idx] {
                return false;
            }
            seen[idx] = true;
        }
        true
    }

    /// Mean of normalized thresholds (`normalized_at`), theoretically exactly `0.5`.
    pub fn mean(&self) -> f64 {
        let sum: f64 = self
            .ranks
            .iter()
            .map(|&r| (f64::from(r) + 0.5) / (Self::LEN as f64))
            .sum();
        sum / (Self::LEN as f64)
    }

    /// Compute the variance of 4×4 toroidal box-averaged local neighborhoods.
    ///
    /// For white noise of variance `1/12 ≈ 0.0833`, a 4×4 box average has variance `1/(12*16) ≈ 0.0052`.
    /// For true high-pass blue noise, low-frequency energy is strongly suppressed, yielding a
    /// dramatically smaller 4×4 local-average variance (`< 0.0012`).
    pub fn low_pass_variance(&self) -> f64 {
        let mut sum_sq = 0.0_f64;
        for y in 0..Self::SIZE {
            for x in 0..Self::SIZE {
                let mut acc = 0.0_f64;
                for dy in 0..4usize {
                    let yy = (y + dy) & (Self::SIZE - 1);
                    for dx in 0..4usize {
                        let xx = (x + dx) & (Self::SIZE - 1);
                        let v = (f64::from(self.ranks[yy * Self::SIZE + xx]) + 0.5)
                            / (Self::LEN as f64)
                            - 0.5;
                        acc += v;
                    }
                }
                let avg = acc / 16.0;
                sum_sq += avg * avg;
            }
        }
        sum_sq / (Self::LEN as f64)
    }
}

/// Add or subtract a precomputed truncated toroidal Gaussian kernel centered at `idx` in `energy`.
#[inline]
fn update_toroidal_energy(
    energy: &mut [f64; BlueNoiseMask64::LEN],
    idx: usize,
    sign: f64,
    kernel: &[(isize, isize, f64)],
) {
    let cx = (idx & (BlueNoiseMask64::SIZE - 1)) as isize;
    let cy = (idx >> 6) as isize;
    let mask = (BlueNoiseMask64::SIZE - 1) as isize;
    for &(dx, dy, w) in kernel {
        let nx = ((cx + dx) & mask) as usize;
        let ny = ((cy + dy) & mask) as usize;
        energy[(ny << 6) | nx] += sign * w;
    }
}

/// Find the index of the tightest cluster (`state == target_state` with maximum `energy`).
#[inline]
fn find_tightest_cluster(
    binary: &[u8; BlueNoiseMask64::LEN],
    energy: &[f64; BlueNoiseMask64::LEN],
    target_state: u8,
) -> usize {
    let mut best_idx = 0usize;
    let mut best_val = f64::NEG_INFINITY;
    for (i, (&b, &e)) in binary.iter().zip(energy.iter()).enumerate() {
        if b == target_state && e > best_val {
            best_val = e;
            best_idx = i;
        }
    }
    best_idx
}

/// Find the index of the largest void (`state == target_state` with minimum `energy`).
#[inline]
fn find_largest_void(
    binary: &[u8; BlueNoiseMask64::LEN],
    energy: &[f64; BlueNoiseMask64::LEN],
    target_state: u8,
) -> usize {
    let mut best_idx = 0usize;
    let mut best_val = f64::INFINITY;
    for (i, (&b, &e)) in binary.iter().zip(energy.iter()).enumerate() {
        if b == target_state && e < best_val {
            best_val = e;
            best_idx = i;
        }
    }
    best_idx
}

/// Generate a deterministic 64×64 Void-and-Cluster Blue-Noise mask (`sigma = 1.5`).
pub fn generate_blue_noise_64() -> BlueNoiseMask64 {
    const N: usize = BlueNoiseMask64::LEN;
    const INIT_ONES: usize = 410; // ~10% minority density for prototype relaxation.
    const SIGMA: f64 = 1.5;
    const RADIUS: isize = 5;

    // Precompute truncated toroidal Gaussian kernel (11×11 = 121 taps).
    let inv_two_sig2 = 1.0 / (2.0 * SIGMA * SIGMA);
    let mut kernel = Vec::with_capacity(((2 * RADIUS + 1) * (2 * RADIUS + 1)) as usize);
    for dy in -RADIUS..=RADIUS {
        for dx in -RADIUS..=RADIUS {
            let d2 = (dx * dx + dy * dy) as f64;
            let w = (-d2 * inv_two_sig2).exp();
            kernel.push((dx, dy, w));
        }
    }

    // Step 0: Deterministic initial sparse binary pattern via SplitMix64.
    let mut proto_bin = [0u8; N];
    let mut proto_energy = [0.0_f64; N];
    let mut state = 0x243F_6A88_85A3_08D3_u64;
    let mut placed = 0usize;
    while placed < INIT_ONES {
        state = splitmix64(state);
        let idx = (state as usize) & (N - 1);
        if proto_bin[idx] == 0 {
            proto_bin[idx] = 1;
            update_toroidal_energy(&mut proto_energy, idx, 1.0, &kernel);
            placed += 1;
        }
    }

    // Step 1: Relax initial prototype by moving tightest cluster into largest void.
    for _ in 0..512 {
        let cluster = find_tightest_cluster(&proto_bin, &proto_energy, 1);
        proto_bin[cluster] = 0;
        update_toroidal_energy(&mut proto_energy, cluster, -1.0, &kernel);

        let void = find_largest_void(&proto_bin, &proto_energy, 0);
        proto_bin[void] = 1;
        update_toroidal_energy(&mut proto_energy, void, 1.0, &kernel);

        if void == cluster {
            break;
        }
    }

    let mut ranks = vec![0u16; N];

    // Step 2 (Phase 1): Rank initial ones from (INIT_ONES - 1) down to 0 by removing tightest cluster.
    {
        let mut bin = proto_bin;
        let mut energy = proto_energy;
        for rank in (0..INIT_ONES).rev() {
            let cluster = find_tightest_cluster(&bin, &energy, 1);
            bin[cluster] = 0;
            update_toroidal_energy(&mut energy, cluster, -1.0, &kernel);
            ranks[cluster] = rank as u16;
        }
    }

    // Step 3 (Phase 2): Rank from INIT_ONES up to (N/2 - 1) by filling largest void among 0s.
    let half = N / 2;
    let mut bin = proto_bin;
    let mut energy = proto_energy;
    for rank in INIT_ONES..half {
        let void = find_largest_void(&bin, &energy, 0);
        bin[void] = 1;
        update_toroidal_energy(&mut energy, void, 1.0, &kernel);
        ranks[void] = rank as u16;
    }

    // Step 4 (Phase 3): Invert minority/majority -> track Gaussian energy of remaining 0s and
    // repeatedly pick the tightest cluster of 0s (maximum zero-energy among 0s).
    let mut zero_energy = [0.0_f64; N];
    for (i, &b) in bin.iter().enumerate() {
        if b == 0 {
            update_toroidal_energy(&mut zero_energy, i, 1.0, &kernel);
        }
    }
    for rank in half..N {
        let zero_cluster = find_tightest_cluster(&bin, &zero_energy, 0);
        bin[zero_cluster] = 1;
        update_toroidal_energy(&mut zero_energy, zero_cluster, -1.0, &kernel);
        ranks[zero_cluster] = rank as u16;
    }

    let boxed: Box<[u16; N]> = ranks
        .into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!("blue noise mask length is exactly 4096"));
    BlueNoiseMask64 { ranks: boxed }
}

static GLOBAL_BLUE_NOISE_64: OnceLock<BlueNoiseMask64> = OnceLock::new();

/// Access the lazily-initialized deterministic 64×64 Blue-Noise mask singleton.
#[inline]
pub fn global_blue_noise_64() -> &'static BlueNoiseMask64 {
    GLOBAL_BLUE_NOISE_64.get_or_init(generate_blue_noise_64)
}

// ============================================================================
// Linear16 -> sRGB8 Banding-Free Dithering Pipelines
// ============================================================================

/// Convert a premultiplied Linear16 pixel into continuous straight sRGB floats in `[0.0, 255.0]`.
#[inline]
fn linear16_premul_to_srgb_straight_f32_255(px: super::Rgba16Premul) -> [f32; 4] {
    if px.a == 0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let st = unpremultiply_u16(px);
    const SCALE: f32 = 255.0 / 65_535.0;
    let sr = f32::from(linear16_to_srgb16_fast(st.r)) * SCALE;
    let sg = f32::from(linear16_to_srgb16_fast(st.g)) * SCALE;
    let sb = f32::from(linear16_to_srgb16_fast(st.b)) * SCALE;
    let sa = f32::from(st.a) * SCALE;
    [sr, sg, sb, sa]
}

/// Quantize a continuous `[0.0, 255.0]` value with zero-mean dither offset `noise`, keeping exact
/// endpoints `0.0` and `255.0` speck-free.
#[inline(always)]
fn quantize_channel_with_noise(val_255: f32, noise: f32) -> u8 {
    if val_255 <= 0.0 {
        return 0;
    }
    if val_255 >= 255.0 {
        return 255;
    }
    (val_255 + noise + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// Evaluate point-wise dither offset for non-error-diffusion methods.
#[inline]
fn point_dither_offset(
    x: u32,
    y: u32,
    channel: u32,
    config: &DitherConfig,
    blue_noise: Option<&BlueNoiseMask64>,
) -> f32 {
    let ch = if config.decorrelate_channels {
        channel
    } else {
        0
    };
    let strength = config.strength.clamp(0.0, 2.0);
    if strength == 0.0 {
        return 0.0;
    }
    match config.method {
        DitherMethod::None => 0.0,
        DitherMethod::OrderedBayer4x4 => bayer4_centered(x.wrapping_add(ch * 3), y) * strength,
        DitherMethod::OrderedBayer8x8 => {
            bayer8_centered(x.wrapping_add(ch * 5), y.wrapping_add(ch * 3)) * strength
        }
        DitherMethod::Tpdf => tpdf_noise(x, y, ch, config.seed) * strength,
        DitherMethod::BlueNoise64 => {
            let bn = match blue_noise {
                Some(b) => b,
                None => global_blue_noise_64(),
            };
            // Decorrelate channels by toroidal prime offsets (preserves exact blue-noise spectrum!).
            let sx = x.wrapping_add(ch * 17).wrapping_add(config.seed as u32);
            let sy = y
                .wrapping_add(ch * 31)
                .wrapping_add((config.seed >> 32) as u32);
            bn.centered_at(sx, sy) * strength
        }
        DitherMethod::FloydSteinberg
        | DitherMethod::Atkinson
        | DitherMethod::Stucki
        | DitherMethod::JarvisJudiceNinke => 0.0,
    }
}

/// Error-diffusion kernel tap `(dx, dy, weight)`.
struct DiffTap {
    dx: isize,
    dy: usize,
    weight: f32,
}

const FLOYD_STEINBERG_TAPS: [DiffTap; 4] = [
    DiffTap {
        dx: 1,
        dy: 0,
        weight: 7.0 / 16.0,
    },
    DiffTap {
        dx: -1,
        dy: 1,
        weight: 3.0 / 16.0,
    },
    DiffTap {
        dx: 0,
        dy: 1,
        weight: 5.0 / 16.0,
    },
    DiffTap {
        dx: 1,
        dy: 1,
        weight: 1.0 / 16.0,
    },
];

const ATKINSON_TAPS: [DiffTap; 6] = [
    DiffTap {
        dx: 1,
        dy: 0,
        weight: 1.0 / 8.0,
    },
    DiffTap {
        dx: 2,
        dy: 0,
        weight: 1.0 / 8.0,
    },
    DiffTap {
        dx: -1,
        dy: 1,
        weight: 1.0 / 8.0,
    },
    DiffTap {
        dx: 0,
        dy: 1,
        weight: 1.0 / 8.0,
    },
    DiffTap {
        dx: 1,
        dy: 1,
        weight: 1.0 / 8.0,
    },
    DiffTap {
        dx: 0,
        dy: 2,
        weight: 1.0 / 8.0,
    },
];

const STUCKI_TAPS: [DiffTap; 12] = [
    DiffTap {
        dx: 1,
        dy: 0,
        weight: 8.0 / 42.0,
    },
    DiffTap {
        dx: 2,
        dy: 0,
        weight: 4.0 / 42.0,
    },
    DiffTap {
        dx: -2,
        dy: 1,
        weight: 2.0 / 42.0,
    },
    DiffTap {
        dx: -1,
        dy: 1,
        weight: 4.0 / 42.0,
    },
    DiffTap {
        dx: 0,
        dy: 1,
        weight: 8.0 / 42.0,
    },
    DiffTap {
        dx: 1,
        dy: 1,
        weight: 4.0 / 42.0,
    },
    DiffTap {
        dx: 2,
        dy: 1,
        weight: 2.0 / 42.0,
    },
    DiffTap {
        dx: -2,
        dy: 2,
        weight: 1.0 / 42.0,
    },
    DiffTap {
        dx: -1,
        dy: 2,
        weight: 2.0 / 42.0,
    },
    DiffTap {
        dx: 0,
        dy: 2,
        weight: 4.0 / 42.0,
    },
    DiffTap {
        dx: 1,
        dy: 2,
        weight: 2.0 / 42.0,
    },
    DiffTap {
        dx: 2,
        dy: 2,
        weight: 1.0 / 42.0,
    },
];

const JJN_TAPS: [DiffTap; 12] = [
    DiffTap {
        dx: 1,
        dy: 0,
        weight: 7.0 / 48.0,
    },
    DiffTap {
        dx: 2,
        dy: 0,
        weight: 5.0 / 48.0,
    },
    DiffTap {
        dx: -2,
        dy: 1,
        weight: 3.0 / 48.0,
    },
    DiffTap {
        dx: -1,
        dy: 1,
        weight: 5.0 / 48.0,
    },
    DiffTap {
        dx: 0,
        dy: 1,
        weight: 7.0 / 48.0,
    },
    DiffTap {
        dx: 1,
        dy: 1,
        weight: 5.0 / 48.0,
    },
    DiffTap {
        dx: 2,
        dy: 1,
        weight: 3.0 / 48.0,
    },
    DiffTap {
        dx: -2,
        dy: 2,
        weight: 1.0 / 48.0,
    },
    DiffTap {
        dx: -1,
        dy: 2,
        weight: 3.0 / 48.0,
    },
    DiffTap {
        dx: 0,
        dy: 2,
        weight: 5.0 / 48.0,
    },
    DiffTap {
        dx: 1,
        dy: 2,
        weight: 3.0 / 48.0,
    },
    DiffTap {
        dx: 2,
        dy: 2,
        weight: 1.0 / 48.0,
    },
];

#[inline]
fn diffusion_taps(method: DitherMethod) -> Option<&'static [DiffTap]> {
    match method {
        DitherMethod::FloydSteinberg => Some(&FLOYD_STEINBERG_TAPS),
        DitherMethod::Atkinson => Some(&ATKINSON_TAPS),
        DitherMethod::Stucki => Some(&STUCKI_TAPS),
        DitherMethod::JarvisJudiceNinke => Some(&JJN_TAPS),
        _ => None,
    }
}

/// Dither a 16-bit linear-light [`LinearSurface16`] into a straight-alpha sRGB8 RGBA byte buffer
/// (`width * height * 4`).
pub fn dither_surface_to_rgba8_straight(
    surface: &LinearSurface16,
    config: &DitherConfig,
) -> Vec<u8> {
    if config.method == DitherMethod::None || config.strength <= 0.0 {
        return surface.to_srgb_straight_u8();
    }

    let w = surface.width() as usize;
    let h = surface.height() as usize;
    let mut out = vec![0u8; w * h * 4];

    if let Some(taps) = diffusion_taps(config.method) {
        let strength = config.strength.clamp(0.0, 2.0);
        // 3-row padded ring buffer (`pad = 2` on each side -> no horizontal bounds branches).
        let stride = w + 4;
        let mut err_rows = [
            vec![[0.0_f32; 4]; stride],
            vec![[0.0_f32; 4]; stride],
            vec![[0.0_f32; 4]; stride],
        ];
        let channels = if config.dither_alpha { 4usize } else { 3usize };

        for y in 0..h {
            let src_row = surface.row(y as u32);
            let reverse = config.serpentine && (y & 1) == 1;
            let dir: isize = if reverse { -1 } else { 1 };

            for step in 0..w {
                let x = if reverse { w - 1 - step } else { step };
                let px = src_row[x];
                let dst_off = (y * w + x) * 4;
                if px.a == 0 {
                    out[dst_off..dst_off + 4].copy_from_slice(&[0, 0, 0, 0]);
                    continue;
                }
                let base = linear16_premul_to_srgb_straight_f32_255(px);
                let ex = x + 2;
                let acc = err_rows[0][ex];
                let mut err = [0.0_f32; 4];

                for c in 0..channels {
                    let target = (base[c] + acc[c] * strength).clamp(0.0, 255.0);
                    let q = (target + 0.5).floor().clamp(0.0, 255.0) as u8;
                    out[dst_off + c] = q;
                    err[c] = target - f32::from(q);
                }
                if !config.dither_alpha {
                    out[dst_off + 3] = (base[3] + 0.5).floor().clamp(0.0, 255.0) as u8;
                }

                for tap in taps {
                    let nx = (ex as isize + tap.dx * dir) as usize;
                    let ny = tap.dy;
                    let slot = &mut err_rows[ny][nx];
                    for c in 0..channels {
                        slot[c] += err[c] * tap.weight;
                    }
                }
            }

            // Rotate the 3-row error ring buffer and clear the recycled bottom row.
            err_rows.swap(0, 1);
            err_rows.swap(1, 2);
            err_rows[2].fill([0.0_f32; 4]);
        }
        return out;
    }

    // Point-wise dithering (TPDF, BlueNoise64, OrderedBayer4x4, OrderedBayer8x8).
    let blue_noise = if config.method == DitherMethod::BlueNoise64 {
        Some(global_blue_noise_64())
    } else {
        None
    };

    for y in 0..h {
        let src_row = surface.row(y as u32);
        let row_off = y * w * 4;
        for (x, &px) in src_row.iter().enumerate() {
            let off = row_off + x * 4;
            if px.a == 0 {
                continue;
            }
            let base = linear16_premul_to_srgb_straight_f32_255(px);
            let xu = x as u32;
            let yu = y as u32;
            let nr = point_dither_offset(xu, yu, 0, config, blue_noise);
            let ng = point_dither_offset(xu, yu, 1, config, blue_noise);
            let nb = point_dither_offset(xu, yu, 2, config, blue_noise);
            out[off] = quantize_channel_with_noise(base[0], nr);
            out[off + 1] = quantize_channel_with_noise(base[1], ng);
            out[off + 2] = quantize_channel_with_noise(base[2], nb);
            out[off + 3] = if config.dither_alpha {
                let na = point_dither_offset(xu, yu, 3, config, blue_noise);
                quantize_channel_with_noise(base[3], na)
            } else {
                (base[3] + 0.5).floor().clamp(0.0, 255.0) as u8
            };
        }
    }
    out
}

/// Dither a 16-bit linear-light [`LinearSurface16`] into a premultiplied sRGB8 RGBA byte buffer.
pub fn dither_surface_to_rgba8_premul(surface: &LinearSurface16, config: &DitherConfig) -> Vec<u8> {
    let mut data = dither_surface_to_rgba8_straight(surface, config);
    for px in data.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let a32 = u32::from(a);
            for ch in &mut px[0..3] {
                let t = u32::from(*ch) * a32 + 128;
                *ch = ((t + (t >> 8)) >> 8) as u8;
            }
        }
    }
    data
}

/// Dither a 16-bit linear-light [`LinearSurface16`] into bit-packed premultiplied `u32` pixels
/// (`0xAABBGGRR`) matching [`crate::renderer::raster_2d::SoftwareRasterizer`].
pub fn dither_surface_to_packed_premul(
    surface: &LinearSurface16,
    config: &DitherConfig,
) -> Vec<u32> {
    let premul = dither_surface_to_rgba8_premul(surface, config);
    let mut out = Vec::with_capacity(surface.pixel_count());
    for px in premul.as_chunks::<4>().0 {
        out.push(pack_premul(px[0], px[1], px[2], px[3]));
    }
    out
}

/// Dither a 16-bit linear-light [`LinearSurface16`] directly into a straight sRGB8 [`RgbaImage`].
pub fn dither_surface_to_rgba_image(surface: &LinearSurface16, config: &DitherConfig) -> RgbaImage {
    RgbaImage {
        width: surface.width(),
        height: surface.height(),
        data: dither_surface_to_rgba8_straight(surface, config),
    }
}

// ============================================================================
// CIE L*a*b* Perceptual Color Space & Delta-E76 / CIEDE2000 Distance
// ============================================================================

/// CIE 1976 L\*a\*b\* perceptual color coordinates (D65 illuminant, 2° standard observer).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LabColor {
    /// Lightness in `[0.0, 100.0]`.
    pub l: f32,
    /// Green–red opponent axis (approximately `[-128.0, +127.0]`).
    pub a: f32,
    /// Blue–yellow opponent axis (approximately `[-128.0, +127.0]`).
    pub b: f32,
}

impl LabColor {
    #[inline(always)]
    pub const fn new(l: f32, a: f32, b: f32) -> Self {
        Self { l, a, b }
    }

    /// Squared Euclidean CIE76 distance (avoids `sqrt` for fast nearest-neighbor palette queries).
    #[inline(always)]
    pub fn dist_sq(self, other: Self) -> f32 {
        let dl = self.l - other.l;
        let da = self.a - other.a;
        let db = self.b - other.b;
        dl * dl + da * da + db * db
    }
}

const LAB_EPSILON: f32 = 216.0 / 24_389.0; // (6/29)^3
const LAB_KAPPA: f32 = 24_389.0 / 27.0; // (29/3)^3
const D65_XN: f32 = 0.950_47;
const D65_YN: f32 = 1.000_00;
const D65_ZN: f32 = 1.088_83;

#[inline]
fn lab_f(t: f32) -> f32 {
    if t > LAB_EPSILON {
        t.cbrt()
    } else {
        (LAB_KAPPA * t + 16.0) * (1.0 / 116.0)
    }
}

#[inline]
fn lab_f_inv(t: f32) -> f32 {
    let t3 = t * t * t;
    if t3 > LAB_EPSILON {
        t3
    } else {
        (116.0 * t - 16.0) / LAB_KAPPA
    }
}

/// Convert linear-light RGB `[r, g, b]` in `[0.0, 1.0]` to D65 CIE L\*a\*b\*.
#[inline]
pub fn linear_f32_to_lab(rgb: [f32; 3]) -> LabColor {
    let r = rgb[0].clamp(0.0, 1.0);
    let g = rgb[1].clamp(0.0, 1.0);
    let b = rgb[2].clamp(0.0, 1.0);

    // sRGB D65 -> CIE XYZ
    let x = 0.412_456_4 * r + 0.357_576_1 * g + 0.180_437_5 * b;
    let y = 0.212_672_9 * r + 0.715_152_2 * g + 0.072_175_0 * b;
    let z = 0.019_333_9 * r + 0.119_192 * g + 0.950_304_1 * b;

    let fx = lab_f(x / D65_XN);
    let fy = lab_f(y / D65_YN);
    let fz = lab_f(z / D65_ZN);

    LabColor {
        l: 116.0 * fy - 16.0,
        a: 500.0 * (fx - fy),
        b: 200.0 * (fy - fz),
    }
}

/// Convert an 8-bit sRGB `[r, g, b]` triplet to D65 CIE L\*a\*b\*.
#[inline]
pub fn srgb_u8_to_lab(rgb: [u8; 3]) -> LabColor {
    const INV: f32 = 1.0 / 65_535.0;
    let lr = f32::from(srgb_u8_to_linear16(rgb[0])) * INV;
    let lg = f32::from(srgb_u8_to_linear16(rgb[1])) * INV;
    let lb = f32::from(srgb_u8_to_linear16(rgb[2])) * INV;
    linear_f32_to_lab([lr, lg, lb])
}

/// Convert D65 CIE L\*a\*b\* back to 8-bit sRGB `[r, g, b]` (clamped to the sRGB gamut).
#[inline]
pub fn lab_to_srgb_u8(lab: LabColor) -> [u8; 3] {
    let fy = (lab.l + 16.0) * (1.0 / 116.0);
    let fx = fy + lab.a * (1.0 / 500.0);
    let fz = fy - lab.b * (1.0 / 200.0);

    let x = D65_XN * lab_f_inv(fx);
    let y = D65_YN * lab_f_inv(fy);
    let z = D65_ZN * lab_f_inv(fz);

    let r = (3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z).clamp(0.0, 1.0);
    let g = (-0.969_266 * x + 1.876_010_8 * y + 0.041_556_0 * z).clamp(0.0, 1.0);
    let b = (0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z).clamp(0.0, 1.0);

    let luts = global_luts();
    [
        luts.linear16_to_srgb8[(r * 65_535.0 + 0.5) as usize],
        luts.linear16_to_srgb8[(g * 65_535.0 + 0.5) as usize],
        luts.linear16_to_srgb8[(b * 65_535.0 + 0.5) as usize],
    ]
}

/// CIE 1976 Euclidean perceptual color difference (`ΔE*ab`).
#[inline]
pub fn delta_e76(c1: LabColor, c2: LabColor) -> f32 {
    c1.dist_sq(c2).sqrt()
}

/// Full CIEDE2000 perceptual color difference (`ΔE00`, Sharma/Wu/Dalal 2005, `kL = kC = kH = 1`).
pub fn delta_e2000(c1: LabColor, c2: LabColor) -> f32 {
    let deg_to_rad = PI_F32 / 180.0;
    let rad_to_deg = 180.0 / PI_F32;

    let c1_star = (c1.a * c1.a + c1.b * c1.b).sqrt();
    let c2_star = (c2.a * c2.a + c2.b * c2.b).sqrt();
    let c_bar = 0.5 * (c1_star + c2_star);
    let c_bar7 = c_bar.powi(7);
    let g = 0.5 * (1.0 - (c_bar7 / (c_bar7 + 25.0_f32.powi(7))).sqrt());

    let a1_p = (1.0 + g) * c1.a;
    let a2_p = (1.0 + g) * c2.a;
    let c1_p = (a1_p * a1_p + c1.b * c1.b).sqrt();
    let c2_p = (a2_p * a2_p + c2.b * c2.b).sqrt();

    let h_prime = |b: f32, ap: f32| -> f32 {
        if b.abs() <= 1e-10 && ap.abs() <= 1e-10 {
            0.0
        } else {
            let deg = b.atan2(ap) * rad_to_deg;
            if deg < 0.0 { deg + 360.0 } else { deg }
        }
    };
    let h1_p = h_prime(c1.b, a1_p);
    let h2_p = h_prime(c2.b, a2_p);

    let dl_p = c2.l - c1.l;
    let dc_p = c2_p - c1_p;

    let dh_p = if c1_p * c2_p <= 1e-10 {
        0.0
    } else {
        let diff = h2_p - h1_p;
        if diff.abs() <= 180.0 {
            diff
        } else if diff > 180.0 {
            diff - 360.0
        } else {
            diff + 360.0
        }
    };
    let big_dh_p = 2.0 * (c1_p * c2_p).sqrt() * (0.5 * dh_p * deg_to_rad).sin();

    let l_bar_p = 0.5 * (c1.l + c2.l);
    let c_bar_p = 0.5 * (c1_p + c2_p);
    let h_bar_p = if c1_p * c2_p <= 1e-10 {
        h1_p + h2_p
    } else if (h1_p - h2_p).abs() <= 180.0 {
        0.5 * (h1_p + h2_p)
    } else if h1_p + h2_p < 360.0 {
        0.5 * (h1_p + h2_p + 360.0)
    } else {
        0.5 * (h1_p + h2_p - 360.0)
    };

    let t = 1.0 - 0.17 * ((h_bar_p - 30.0) * deg_to_rad).cos()
        + 0.24 * ((2.0 * h_bar_p) * deg_to_rad).cos()
        + 0.32 * ((3.0 * h_bar_p + 6.0) * deg_to_rad).cos()
        - 0.20 * ((4.0 * h_bar_p - 63.0) * deg_to_rad).cos();

    let l_minus_50_sq = (l_bar_p - 50.0) * (l_bar_p - 50.0);
    let s_l = 1.0 + (0.015 * l_minus_50_sq) / (20.0 + l_minus_50_sq).sqrt();
    let s_c = 1.0 + 0.045 * c_bar_p;
    let s_h = 1.0 + 0.015 * c_bar_p * t;

    let d_theta = 30.0 * (-(((h_bar_p - 275.0) / 25.0).powi(2))).exp();
    let c_bar_p7 = c_bar_p.powi(7);
    let r_c = 2.0 * (c_bar_p7 / (c_bar_p7 + 25.0_f32.powi(7))).sqrt();
    let r_t = -(2.0 * d_theta * deg_to_rad).sin() * r_c;

    let term_l = dl_p / s_l;
    let term_c = dc_p / s_c;
    let term_h = big_dh_p / s_h;

    (term_l * term_l + term_c * term_c + term_h * term_h + r_t * term_c * term_h)
        .max(0.0)
        .sqrt()
}

// ============================================================================
// Optimal 256-Color Palette Quantization (Xiaolin Wu & Perceptual Median-Cut)
// ============================================================================

/// Palette generation algorithm for 8-bit indexed color export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum QuantizeMethod {
    /// Xiaolin Wu's 1992 3D variance-minimizing dynamic-programming color quantizer.
    #[default]
    Wu,
    /// Perceptual CIE L\*a\*b\* weighted Median-Cut quantizer.
    MedianCut,
}

/// Single entry in an [`IndexedPalette`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaletteEntry {
    /// Representative straight sRGB8 `[r, g, b, a]` color.
    pub rgba: [u8; 4],
    /// Precomputed D65 CIE L\*a\*b\* coordinates for perceptual nearest-neighbor matching.
    pub lab: LabColor,
    /// Number of source pixels assigned to this cluster during quantization.
    pub weight: u64,
}

/// Optimal indexed color palette (`1..=256` entries) with perceptual CIE Lab lookup.
#[derive(Debug, Clone)]
pub struct IndexedPalette {
    pub entries: Vec<PaletteEntry>,
    pub transparent_index: Option<u8>,
}

impl IndexedPalette {
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Find the nearest palette entry index using perceptual CIE L\*a\*b\* distance.
    pub fn nearest_index_lab(&self, lab: LabColor, alpha: u8, alpha_threshold: u8) -> u8 {
        if alpha < alpha_threshold
            && let Some(ti) = self.transparent_index
        {
            return ti;
        }
        let mut best_idx = 0u8;
        let mut best_dist = f32::INFINITY;
        for (i, entry) in self.entries.iter().enumerate() {
            if self.transparent_index == Some(i as u8) {
                continue;
            }
            let d = lab.dist_sq(entry.lab);
            if d < best_dist {
                best_dist = d;
                best_idx = i as u8;
            }
        }
        best_idx
    }

    /// Find the nearest palette entry index for a straight sRGB8 `[r, g, b, a]` pixel.
    #[inline]
    pub fn nearest_index_rgba(&self, rgba: [u8; 4], alpha_threshold: u8) -> u8 {
        if rgba[3] < alpha_threshold
            && let Some(ti) = self.transparent_index
        {
            return ti;
        }
        let lab = srgb_u8_to_lab([rgba[0], rgba[1], rgba[2]]);
        self.nearest_index_lab(lab, rgba[3], alpha_threshold)
    }
}

/// Quantized indexed-color raster image (`width * height` palette indices).
#[derive(Debug, Clone)]
pub struct IndexedImage {
    pub width: u32,
    pub height: u32,
    pub palette: IndexedPalette,
    pub indices: Vec<u8>,
}

impl IndexedImage {
    /// Expand the indexed image back to a straight sRGB8 RGBA byte buffer (`width * height * 4`).
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.indices.len() * 4);
        for &idx in &self.indices {
            let rgba = self
                .palette
                .entries
                .get(usize::from(idx))
                .map_or([0, 0, 0, 0], |e| e.rgba);
            out.extend_from_slice(&rgba);
        }
        out
    }

    /// Expand the indexed image back to a straight sRGB8 [`RgbaImage`].
    pub fn to_rgba_image(&self) -> RgbaImage {
        RgbaImage {
            width: self.width,
            height: self.height,
            data: self.to_rgba8(),
        }
    }
}

/// Configuration for [`quantize_surface_to_indexed`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuantizationConfig {
    /// Maximum number of colors in the output palette (`1..=256`).
    pub max_colors: usize,
    /// Palette clustering algorithm (`Wu` or `MedianCut`).
    pub method: QuantizeMethod,
    /// Dithering applied while mapping pixels onto the palette.
    pub dither: DitherConfig,
    /// Reserve an explicit transparent palette entry when transparent pixels are present.
    pub preserve_transparency: bool,
    /// Alpha values strictly below this threshold map to the transparent index (default `128`).
    pub alpha_threshold: u8,
}

impl Default for QuantizationConfig {
    fn default() -> Self {
        Self {
            max_colors: 256,
            method: QuantizeMethod::Wu,
            dither: DitherConfig::floyd_steinberg(),
            preserve_transparency: true,
            alpha_threshold: 128,
        }
    }
}

/// Perceptual quality metrics for a quantized [`IndexedImage`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuantizationReport {
    pub palette_size: usize,
    pub mean_delta_e76: f64,
    pub max_delta_e76: f64,
    pub psnr_db: f64,
}

// ---------- Xiaolin Wu 3D Variance-Minimizing Color Quantizer ----------

const WU_BINS: usize = 33; // 0..=32 (1..=32 are 5-bit color buckets, 0 is prefix sentinel)
const WU_CUBE: usize = WU_BINS * WU_BINS * WU_BINS;

#[inline(always)]
const fn wu_idx(r: usize, g: usize, b: usize) -> usize {
    (r * WU_BINS + g) * WU_BINS + b
}

#[derive(Debug, Clone, Copy)]
struct WuBox {
    r0: usize,
    r1: usize,
    g0: usize,
    g1: usize,
    b0: usize,
    b1: usize,
    vol: usize,
}

struct WuMoments {
    wt: Vec<i64>,
    mr: Vec<i64>,
    mg: Vec<i64>,
    mb: Vec<i64>,
    m2: Vec<f64>,
}

impl WuMoments {
    fn from_srgb_pixels(rgba: &[u8], alpha_threshold: u8) -> (Self, bool) {
        let mut wt = vec![0i64; WU_CUBE];
        let mut mr = vec![0i64; WU_CUBE];
        let mut mg = vec![0i64; WU_CUBE];
        let mut mb = vec![0i64; WU_CUBE];
        let mut m2 = vec![0.0_f64; WU_CUBE];
        let mut has_transparent = false;

        for px in rgba.as_chunks::<4>().0 {
            if px[3] < alpha_threshold {
                has_transparent = true;
                continue;
            }
            let r = i64::from(px[0]);
            let g = i64::from(px[1]);
            let b = i64::from(px[2]);
            let ri = (px[0] >> 3) as usize + 1;
            let gi = (px[1] >> 3) as usize + 1;
            let bi = (px[2] >> 3) as usize + 1;
            let idx = wu_idx(ri, gi, bi);
            wt[idx] += 1;
            mr[idx] += r;
            mg[idx] += g;
            mb[idx] += b;
            m2[idx] += (r * r + g * g + b * b) as f64;
        }

        // Convert 3D histogram into 3D cumulative prefix sums (moments).
        for r in 1..WU_BINS {
            let mut area = [0i64; WU_BINS];
            let mut area_r = [0i64; WU_BINS];
            let mut area_g = [0i64; WU_BINS];
            let mut area_b = [0i64; WU_BINS];
            let mut area2 = [0.0_f64; WU_BINS];

            for g in 1..WU_BINS {
                let mut line = 0i64;
                let mut line_r = 0i64;
                let mut line_g = 0i64;
                let mut line_b = 0i64;
                let mut line2 = 0.0_f64;

                for b in 1..WU_BINS {
                    let cur = wu_idx(r, g, b);
                    let prev_r = wu_idx(r - 1, g, b);
                    line += wt[cur];
                    line_r += mr[cur];
                    line_g += mg[cur];
                    line_b += mb[cur];
                    line2 += m2[cur];

                    area[b] += line;
                    area_r[b] += line_r;
                    area_g[b] += line_g;
                    area_b[b] += line_b;
                    area2[b] += line2;

                    wt[cur] = wt[prev_r] + area[b];
                    mr[cur] = mr[prev_r] + area_r[b];
                    mg[cur] = mg[prev_r] + area_g[b];
                    mb[cur] = mb[prev_r] + area_b[b];
                    m2[cur] = m2[prev_r] + area2[b];
                }
            }
        }

        (Self { wt, mr, mg, mb, m2 }, has_transparent)
    }

    #[inline]
    fn vol_i64(cube: &WuBox, table: &[i64]) -> i64 {
        table[wu_idx(cube.r1, cube.g1, cube.b1)]
            - table[wu_idx(cube.r1, cube.g1, cube.b0)]
            - table[wu_idx(cube.r1, cube.g0, cube.b1)]
            + table[wu_idx(cube.r1, cube.g0, cube.b0)]
            - table[wu_idx(cube.r0, cube.g1, cube.b1)]
            + table[wu_idx(cube.r0, cube.g1, cube.b0)]
            + table[wu_idx(cube.r0, cube.g0, cube.b1)]
            - table[wu_idx(cube.r0, cube.g0, cube.b0)]
    }

    #[inline]
    fn vol_f64(cube: &WuBox, table: &[f64]) -> f64 {
        table[wu_idx(cube.r1, cube.g1, cube.b1)]
            - table[wu_idx(cube.r1, cube.g1, cube.b0)]
            - table[wu_idx(cube.r1, cube.g0, cube.b1)]
            + table[wu_idx(cube.r1, cube.g0, cube.b0)]
            - table[wu_idx(cube.r0, cube.g1, cube.b1)]
            + table[wu_idx(cube.r0, cube.g1, cube.b0)]
            + table[wu_idx(cube.r0, cube.g0, cube.b1)]
            - table[wu_idx(cube.r0, cube.g0, cube.b0)]
    }

    #[inline]
    fn bottom_i64(cube: &WuBox, dir: u8, table: &[i64]) -> i64 {
        match dir {
            0 => {
                -table[wu_idx(cube.r0, cube.g1, cube.b1)]
                    + table[wu_idx(cube.r0, cube.g1, cube.b0)]
                    + table[wu_idx(cube.r0, cube.g0, cube.b1)]
                    - table[wu_idx(cube.r0, cube.g0, cube.b0)]
            }
            1 => {
                -table[wu_idx(cube.r1, cube.g0, cube.b1)]
                    + table[wu_idx(cube.r1, cube.g0, cube.b0)]
                    + table[wu_idx(cube.r0, cube.g0, cube.b1)]
                    - table[wu_idx(cube.r0, cube.g0, cube.b0)]
            }
            _ => {
                -table[wu_idx(cube.r1, cube.g1, cube.b0)]
                    + table[wu_idx(cube.r1, cube.g0, cube.b0)]
                    + table[wu_idx(cube.r0, cube.g1, cube.b0)]
                    - table[wu_idx(cube.r0, cube.g0, cube.b0)]
            }
        }
    }

    #[inline]
    fn top_i64(cube: &WuBox, dir: u8, pos: usize, table: &[i64]) -> i64 {
        match dir {
            0 => {
                table[wu_idx(pos, cube.g1, cube.b1)]
                    - table[wu_idx(pos, cube.g1, cube.b0)]
                    - table[wu_idx(pos, cube.g0, cube.b1)]
                    + table[wu_idx(pos, cube.g0, cube.b0)]
            }
            1 => {
                table[wu_idx(cube.r1, pos, cube.b1)]
                    - table[wu_idx(cube.r1, pos, cube.b0)]
                    - table[wu_idx(cube.r0, pos, cube.b1)]
                    + table[wu_idx(cube.r0, pos, cube.b0)]
            }
            _ => {
                table[wu_idx(cube.r1, cube.g1, pos)]
                    - table[wu_idx(cube.r1, cube.g0, pos)]
                    - table[wu_idx(cube.r0, cube.g1, pos)]
                    + table[wu_idx(cube.r0, cube.g0, pos)]
            }
        }
    }

    fn variance(&self, cube: &WuBox) -> f64 {
        let w = Self::vol_i64(cube, &self.wt);
        if w <= 0 {
            return 0.0;
        }
        let dr = Self::vol_i64(cube, &self.mr) as f64;
        let dg = Self::vol_i64(cube, &self.mg) as f64;
        let db = Self::vol_i64(cube, &self.mb) as f64;
        let xx = Self::vol_f64(cube, &self.m2);
        (xx - (dr * dr + dg * dg + db * db) / (w as f64)).max(0.0)
    }

    #[allow(clippy::too_many_arguments)]
    fn maximize(
        &self,
        cube: &WuBox,
        dir: u8,
        first: usize,
        last: usize,
        whole_r: i64,
        whole_g: i64,
        whole_b: i64,
        whole_w: i64,
    ) -> (f64, Option<usize>) {
        let base_r = Self::bottom_i64(cube, dir, &self.mr);
        let base_g = Self::bottom_i64(cube, dir, &self.mg);
        let base_b = Self::bottom_i64(cube, dir, &self.mb);
        let base_w = Self::bottom_i64(cube, dir, &self.wt);

        let mut max_score = 0.0_f64;
        let mut best_cut = None;

        for pos in first..last {
            let half_w = base_w + Self::top_i64(cube, dir, pos, &self.wt);
            if half_w <= 0 {
                continue;
            }
            let rem_w = whole_w - half_w;
            if rem_w <= 0 {
                continue;
            }
            let half_r = (base_r + Self::top_i64(cube, dir, pos, &self.mr)) as f64;
            let half_g = (base_g + Self::top_i64(cube, dir, pos, &self.mg)) as f64;
            let half_b = (base_b + Self::top_i64(cube, dir, pos, &self.mb)) as f64;

            let rem_r = (whole_r as f64) - half_r;
            let rem_g = (whole_g as f64) - half_g;
            let rem_b = (whole_b as f64) - half_b;

            let score = (half_r * half_r + half_g * half_g + half_b * half_b) / (half_w as f64)
                + (rem_r * rem_r + rem_g * rem_g + rem_b * rem_b) / (rem_w as f64);
            if score > max_score {
                max_score = score;
                best_cut = Some(pos);
            }
        }
        (max_score, best_cut)
    }

    fn cut(&self, set1: &mut WuBox, set2: &mut WuBox) -> bool {
        let whole_r = Self::vol_i64(set1, &self.mr);
        let whole_g = Self::vol_i64(set1, &self.mg);
        let whole_b = Self::vol_i64(set1, &self.mb);
        let whole_w = Self::vol_i64(set1, &self.wt);

        let (max_r, cut_r) = self.maximize(
            set1,
            0,
            set1.r0 + 1,
            set1.r1,
            whole_r,
            whole_g,
            whole_b,
            whole_w,
        );
        let (max_g, cut_g) = self.maximize(
            set1,
            1,
            set1.g0 + 1,
            set1.g1,
            whole_r,
            whole_g,
            whole_b,
            whole_w,
        );
        let (max_b, cut_b) = self.maximize(
            set1,
            2,
            set1.b0 + 1,
            set1.b1,
            whole_r,
            whole_g,
            whole_b,
            whole_w,
        );

        let (dir, cut_pos) = if max_r >= max_g && max_r >= max_b {
            match cut_r {
                Some(c) => (0u8, c),
                None => return false,
            }
        } else if max_g >= max_r && max_g >= max_b {
            match cut_g {
                Some(c) => (1u8, c),
                None => return false,
            }
        } else {
            match cut_b {
                Some(c) => (2u8, c),
                None => return false,
            }
        };

        set2.r1 = set1.r1;
        set2.g1 = set1.g1;
        set2.b1 = set1.b1;
        match dir {
            0 => {
                set1.r1 = cut_pos;
                set2.r0 = cut_pos;
                set2.g0 = set1.g0;
                set2.b0 = set1.b0;
            }
            1 => {
                set1.g1 = cut_pos;
                set2.r0 = set1.r0;
                set2.g0 = cut_pos;
                set2.b0 = set1.b0;
            }
            _ => {
                set1.b1 = cut_pos;
                set2.r0 = set1.r0;
                set2.g0 = set1.g0;
                set2.b0 = cut_pos;
            }
        }

        set1.vol = (set1.r1 - set1.r0) * (set1.g1 - set1.g0) * (set1.b1 - set1.b0);
        set2.vol = (set2.r1 - set2.r0) * (set2.g1 - set2.g0) * (set2.b1 - set2.b0);
        true
    }
}

/// Build an optimal palette (`1..=256` colors) from `surface` using Xiaolin Wu's 3D
/// variance-minimizing color quantizer.
pub fn quantize_wu(
    surface: &LinearSurface16,
    max_colors: usize,
    preserve_transparency: bool,
) -> CompositorResult<IndexedPalette> {
    if max_colors == 0 || max_colors > 256 {
        return Err(CompositorError::InvalidPaletteSize {
            requested: max_colors,
        });
    }
    let rgba = surface.to_srgb_straight_u8();
    let (moments, has_transparent) = WuMoments::from_srgb_pixels(&rgba, 128);

    let reserve_transparent = preserve_transparency && has_transparent && max_colors > 1;
    let color_budget = if reserve_transparent {
        max_colors - 1
    } else {
        max_colors
    };

    let mut boxes = vec![WuBox {
        r0: 0,
        r1: 32,
        g0: 0,
        g1: 32,
        b0: 0,
        b1: 32,
        vol: 32 * 32 * 32,
    }];
    let mut vv = vec![moments.variance(&boxes[0])];

    let mut next = 0usize;
    while boxes.len() < color_budget {
        let mut child = WuBox {
            r0: 0,
            r1: 0,
            g0: 0,
            g1: 0,
            b0: 0,
            b1: 0,
            vol: 0,
        };
        if moments.cut(&mut boxes[next], &mut child) {
            vv[next] = if boxes[next].vol > 1 {
                moments.variance(&boxes[next])
            } else {
                0.0
            };
            let child_v = if child.vol > 1 {
                moments.variance(&child)
            } else {
                0.0
            };
            boxes.push(child);
            vv.push(child_v);
        } else {
            vv[next] = 0.0;
        }

        let mut best_v = 0.0_f64;
        let mut best_i = 0usize;
        for (i, &v) in vv.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }
        if best_v <= 0.0 {
            break;
        }
        next = best_i;
    }

    let mut entries = Vec::with_capacity(boxes.len() + usize::from(reserve_transparent));
    let mut transparent_index = None;
    if reserve_transparent {
        transparent_index = Some(0);
        entries.push(PaletteEntry {
            rgba: [0, 0, 0, 0],
            lab: LabColor::new(0.0, 0.0, 0.0),
            weight: 0,
        });
    }

    for bx in &boxes {
        let w = WuMoments::vol_i64(bx, &moments.wt);
        if w <= 0 {
            continue;
        }
        let r = ((WuMoments::vol_i64(bx, &moments.mr) + (w >> 1)) / w).clamp(0, 255) as u8;
        let g = ((WuMoments::vol_i64(bx, &moments.mg) + (w >> 1)) / w).clamp(0, 255) as u8;
        let b = ((WuMoments::vol_i64(bx, &moments.mb) + (w >> 1)) / w).clamp(0, 255) as u8;
        entries.push(PaletteEntry {
            rgba: [r, g, b, 255],
            lab: srgb_u8_to_lab([r, g, b]),
            weight: w as u64,
        });
    }

    if entries.is_empty() {
        entries.push(PaletteEntry {
            rgba: [0, 0, 0, 255],
            lab: LabColor::new(0.0, 0.0, 0.0),
            weight: 0,
        });
    }

    Ok(IndexedPalette {
        entries,
        transparent_index,
    })
}

// ---------- Perceptual CIE Lab Weighted Median-Cut Quantizer ----------

#[derive(Debug, Clone)]
struct LabBucket {
    sum_r: u64,
    sum_g: u64,
    sum_b: u64,
    count: u64,
    lab: LabColor,
}

#[derive(Debug, Clone)]
struct MedianBox {
    items: Vec<LabBucket>,
    total_count: u64,
    score: f64,
    split_axis: u8,
}

impl MedianBox {
    fn from_items(items: Vec<LabBucket>) -> Self {
        let mut total_count = 0u64;
        let mut min_l = f32::INFINITY;
        let mut max_l = f32::NEG_INFINITY;
        let mut min_a = f32::INFINITY;
        let mut max_a = f32::NEG_INFINITY;
        let mut min_b = f32::INFINITY;
        let mut max_b = f32::NEG_INFINITY;

        for item in &items {
            total_count += item.count;
            min_l = min_l.min(item.lab.l);
            max_l = max_l.max(item.lab.l);
            min_a = min_a.min(item.lab.a);
            max_a = max_a.max(item.lab.a);
            min_b = min_b.min(item.lab.b);
            max_b = max_b.max(item.lab.b);
        }

        let span_l = (max_l - min_l).max(0.0) as f64;
        let span_a = (max_a - min_a).max(0.0) as f64;
        let span_b = (max_b - min_b).max(0.0) as f64;

        let (split_axis, max_span) = if span_l >= span_a && span_l >= span_b {
            (0u8, span_l)
        } else if span_a >= span_b {
            (1u8, span_a)
        } else {
            (2u8, span_b)
        };

        // Score balances perceptual Lab extent and pixel population weight.
        let score = if items.len() <= 1 {
            0.0
        } else {
            max_span * (total_count as f64).sqrt()
        };

        Self {
            items,
            total_count,
            score,
            split_axis,
        }
    }

    fn split(mut self) -> (Self, Option<Self>) {
        if self.items.len() <= 1 {
            return (self, None);
        }
        let axis = self.split_axis;
        self.items.sort_by(|x, y| {
            let vx = match axis {
                0 => x.lab.l,
                1 => x.lab.a,
                _ => x.lab.b,
            };
            let vy = match axis {
                0 => y.lab.l,
                1 => y.lab.a,
                _ => y.lab.b,
            };
            vx.total_cmp(&vy)
        });

        let half = self.total_count / 2;
        let mut acc = 0u64;
        let mut split_idx = 1usize;
        for (i, item) in self.items.iter().enumerate() {
            acc += item.count;
            if acc >= half && i > 0 {
                split_idx = i;
                break;
            }
        }
        if split_idx >= self.items.len() {
            split_idx = self.items.len() / 2;
        }
        let right = self.items.split_off(split_idx);
        (Self::from_items(self.items), Some(Self::from_items(right)))
    }

    fn to_palette_entry(&self) -> PaletteEntry {
        if self.total_count == 0 {
            return PaletteEntry {
                rgba: [0, 0, 0, 255],
                lab: LabColor::new(0.0, 0.0, 0.0),
                weight: 0,
            };
        }
        let mut sr = 0u64;
        let mut sg = 0u64;
        let mut sb = 0u64;
        for item in &self.items {
            sr += item.sum_r;
            sg += item.sum_g;
            sb += item.sum_b;
        }
        let half = self.total_count / 2;
        let r = ((sr + half) / self.total_count).min(255) as u8;
        let g = ((sg + half) / self.total_count).min(255) as u8;
        let b = ((sb + half) / self.total_count).min(255) as u8;
        PaletteEntry {
            rgba: [r, g, b, 255],
            lab: srgb_u8_to_lab([r, g, b]),
            weight: self.total_count,
        }
    }
}

/// Build an optimal palette (`1..=256` colors) from `surface` using perceptual CIE L\*a\*b\*
/// weighted Median-Cut clustering.
pub fn quantize_median_cut(
    surface: &LinearSurface16,
    max_colors: usize,
    preserve_transparency: bool,
) -> CompositorResult<IndexedPalette> {
    if max_colors == 0 || max_colors > 256 {
        return Err(CompositorError::InvalidPaletteSize {
            requested: max_colors,
        });
    }
    let rgba = surface.to_srgb_straight_u8();

    // 15-bit RGB histogram (32×32×32 = 32768 bins) retaining exact 8-bit RGB sums per bin.
    const HIST_LEN: usize = 32 * 32 * 32;
    let mut sum_r = vec![0u64; HIST_LEN];
    let mut sum_g = vec![0u64; HIST_LEN];
    let mut sum_b = vec![0u64; HIST_LEN];
    let mut counts = vec![0u64; HIST_LEN];
    let mut has_transparent = false;

    for px in rgba.as_chunks::<4>().0 {
        if px[3] < 128 {
            has_transparent = true;
            continue;
        }
        let idx = ((usize::from(px[0] >> 3)) << 10)
            | ((usize::from(px[1] >> 3)) << 5)
            | usize::from(px[2] >> 3);
        sum_r[idx] += u64::from(px[0]);
        sum_g[idx] += u64::from(px[1]);
        sum_b[idx] += u64::from(px[2]);
        counts[idx] += 1;
    }

    let mut buckets = Vec::new();
    for i in 0..HIST_LEN {
        let c = counts[i];
        if c == 0 {
            continue;
        }
        let half = c / 2;
        let r = ((sum_r[i] + half) / c).min(255) as u8;
        let g = ((sum_g[i] + half) / c).min(255) as u8;
        let b = ((sum_b[i] + half) / c).min(255) as u8;
        buckets.push(LabBucket {
            sum_r: sum_r[i],
            sum_g: sum_g[i],
            sum_b: sum_b[i],
            count: c,
            lab: srgb_u8_to_lab([r, g, b]),
        });
    }

    let reserve_transparent = preserve_transparency && has_transparent && max_colors > 1;
    let color_budget = if reserve_transparent {
        max_colors - 1
    } else {
        max_colors
    };

    let mut entries = Vec::with_capacity(max_colors);
    let mut transparent_index = None;
    if reserve_transparent {
        transparent_index = Some(0);
        entries.push(PaletteEntry {
            rgba: [0, 0, 0, 0],
            lab: LabColor::new(0.0, 0.0, 0.0),
            weight: 0,
        });
    }

    if !buckets.is_empty() {
        let mut boxes = vec![MedianBox::from_items(buckets)];
        while boxes.len() < color_budget {
            let mut best_i = None;
            let mut best_score = 0.0_f64;
            for (i, bx) in boxes.iter().enumerate() {
                if bx.score > best_score {
                    best_score = bx.score;
                    best_i = Some(i);
                }
            }
            let Some(idx) = best_i else {
                break;
            };
            let bx = boxes.swap_remove(idx);
            let (left, right) = bx.split();
            boxes.push(left);
            if let Some(r) = right {
                boxes.push(r);
            } else {
                break;
            }
        }
        for bx in &boxes {
            entries.push(bx.to_palette_entry());
        }
    }

    if entries.is_empty() {
        entries.push(PaletteEntry {
            rgba: [0, 0, 0, 255],
            lab: LabColor::new(0.0, 0.0, 0.0),
            weight: 0,
        });
    }

    Ok(IndexedPalette {
        entries,
        transparent_index,
    })
}

/// Quantize a [`LinearSurface16`] into an optimal [`IndexedImage`] (up to 256 colors) using
/// perceptual CIE L\*a\*b\* nearest-color lookup with optional dithering, and return a
/// [`QuantizationReport`] measuring mean/max `ΔE76` and RGB PSNR.
pub fn quantize_surface_to_indexed(
    surface: &LinearSurface16,
    config: &QuantizationConfig,
) -> CompositorResult<(IndexedImage, QuantizationReport)> {
    let palette = match config.method {
        QuantizeMethod::Wu => {
            quantize_wu(surface, config.max_colors, config.preserve_transparency)?
        }
        QuantizeMethod::MedianCut => {
            quantize_median_cut(surface, config.max_colors, config.preserve_transparency)?
        }
    };

    let w = surface.width() as usize;
    let h = surface.height() as usize;
    let mut indices = vec![0u8; w * h];
    let src_srgb = surface.to_srgb_straight_u8();

    if let Some(taps) = diffusion_taps(config.dither.method)
        && config.dither.strength > 0.0
    {
        let strength = config.dither.strength.clamp(0.0, 1.0);
        let stride = w + 4;
        let mut err_rows = [
            vec![[0.0_f32; 3]; stride],
            vec![[0.0_f32; 3]; stride],
            vec![[0.0_f32; 3]; stride],
        ];

        for y in 0..h {
            let reverse = config.dither.serpentine && (y & 1) == 1;
            let dir: isize = if reverse { -1 } else { 1 };
            for step in 0..w {
                let x = if reverse { w - 1 - step } else { step };
                let off = (y * w + x) * 4;
                let a = src_srgb[off + 3];
                if a < config.alpha_threshold
                    && let Some(ti) = palette.transparent_index
                {
                    indices[y * w + x] = ti;
                    continue;
                }
                let ex = x + 2;
                let acc = err_rows[0][ex];
                let tr = (f32::from(src_srgb[off]) + acc[0] * strength).clamp(0.0, 255.0);
                let tg = (f32::from(src_srgb[off + 1]) + acc[1] * strength).clamp(0.0, 255.0);
                let tb = (f32::from(src_srgb[off + 2]) + acc[2] * strength).clamp(0.0, 255.0);

                let idx = palette.nearest_index_rgba(
                    [(tr + 0.5) as u8, (tg + 0.5) as u8, (tb + 0.5) as u8, a],
                    config.alpha_threshold,
                );
                indices[y * w + x] = idx;
                let chosen = palette.entries[usize::from(idx)].rgba;
                let er = tr - f32::from(chosen[0]);
                let eg = tg - f32::from(chosen[1]);
                let eb = tb - f32::from(chosen[2]);

                for tap in taps {
                    let nx = (ex as isize + tap.dx * dir) as usize;
                    let slot = &mut err_rows[tap.dy][nx];
                    slot[0] += er * tap.weight;
                    slot[1] += eg * tap.weight;
                    slot[2] += eb * tap.weight;
                }
            }
            err_rows.swap(0, 1);
            err_rows.swap(1, 2);
            err_rows[2].fill([0.0_f32; 3]);
        }
    } else {
        let blue_noise = if config.dither.method == DitherMethod::BlueNoise64 {
            Some(global_blue_noise_64())
        } else {
            None
        };
        // Scale point noise slightly for palette dithering (~8 LSBs when palette < 256).
        let scale = if config.dither.method == DitherMethod::None {
            0.0_f32
        } else {
            (256.0 / (palette.len().max(2) as f32))
                .cbrt()
                .clamp(1.0, 6.0)
        };
        for y in 0..h {
            for x in 0..w {
                let off = (y * w + x) * 4;
                let a = src_srgb[off + 3];
                if a < config.alpha_threshold
                    && let Some(ti) = palette.transparent_index
                {
                    indices[y * w + x] = ti;
                    continue;
                }
                let xu = x as u32;
                let yu = y as u32;
                let nr = point_dither_offset(xu, yu, 0, &config.dither, blue_noise) * scale;
                let ng = point_dither_offset(xu, yu, 1, &config.dither, blue_noise) * scale;
                let nb = point_dither_offset(xu, yu, 2, &config.dither, blue_noise) * scale;
                let r = (f32::from(src_srgb[off]) + nr + 0.5).clamp(0.0, 255.0) as u8;
                let g = (f32::from(src_srgb[off + 1]) + ng + 0.5).clamp(0.0, 255.0) as u8;
                let b = (f32::from(src_srgb[off + 2]) + nb + 0.5).clamp(0.0, 255.0) as u8;
                indices[y * w + x] =
                    palette.nearest_index_rgba([r, g, b, a], config.alpha_threshold);
            }
        }
    }

    // Compute perceptual quality report (mean/max ΔE76 and RGB PSNR).
    let mut sum_de = 0.0_f64;
    let mut max_de = 0.0_f64;
    let mut sum_mse = 0.0_f64;
    let mut opaque_count = 0usize;

    for (i, &idx) in indices.iter().enumerate() {
        let off = i * 4;
        let orig = [
            src_srgb[off],
            src_srgb[off + 1],
            src_srgb[off + 2],
            src_srgb[off + 3],
        ];
        let quant = palette.entries[usize::from(idx)].rgba;
        if orig[3] >= config.alpha_threshold {
            let de = f64::from(delta_e76(
                srgb_u8_to_lab([orig[0], orig[1], orig[2]]),
                palette.entries[usize::from(idx)].lab,
            ));
            sum_de += de;
            if de > max_de {
                max_de = de;
            }
            let dr = f64::from(orig[0]) - f64::from(quant[0]);
            let dg = f64::from(orig[1]) - f64::from(quant[1]);
            let db = f64::from(orig[2]) - f64::from(quant[2]);
            sum_mse += dr * dr + dg * dg + db * db;
            opaque_count += 1;
        }
    }

    let (mean_de, psnr_db) = if opaque_count == 0 {
        (0.0, f64::INFINITY)
    } else {
        let mde = sum_de / (opaque_count as f64);
        let mse = sum_mse / ((opaque_count * 3) as f64);
        let psnr = if mse <= 1e-12 {
            99.0
        } else {
            10.0 * (255.0_f64 * 255.0 / mse).log10()
        };
        (mde, psnr)
    };

    let report = QuantizationReport {
        palette_size: palette.len(),
        mean_delta_e76: mean_de,
        max_delta_e76: max_de,
        psnr_db,
    };

    Ok((
        IndexedImage {
            width: surface.width(),
            height: surface.height(),
            palette,
            indices,
        },
        report,
    ))
}
