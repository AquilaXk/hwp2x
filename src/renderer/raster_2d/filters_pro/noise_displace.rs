//! Deterministic SVG 1.1 `feTurbulence`, 2D OpenSimplex-style paper & watermark grain
//! synthesis, bilinear `feDisplacementMap`, and `feTile` pattern repeater.
//!
//! 100% pure Rust, deterministic across native and `wasm32` targets, zero `unsafe`, zero external
//! RNG dependencies.

use std::f64::consts::TAU;

use super::blur_convolve::{EdgeMode, resolve_coord};
use super::{
    AlphaMode, FilterError, FilterResult, RgbaImageBuf, clamp_u8_255, clamp_u8_unit,
    validate_filter_dimensions,
};

// ---------------------------------------------------------------------------
// SVG 1.1 Section 15.24 `feTurbulence` (Park-Miller LCG + Perlin 2D lattice)
// ---------------------------------------------------------------------------

const RAND_M: i64 = 2_147_483_647;
const RAND_A: i64 = 16_807;
const RAND_Q: i64 = 127_773;
const RAND_R: i64 = 2_836;
const B_SIZE: usize = 0x100;
const BM: usize = 0xff;
const PERLIN_N: i32 = 0x1000;

/// Noise synthesis mode for `feTurbulence` (SVG `type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TurbulenceType {
    /// Signed multi-octave Perlin noise mapped to `[0, 1]` via `0.5 * sum + 0.5`.
    #[default]
    FractalNoise,
    /// Absolute-value multi-octave Perlin turbulence (`sum |noise_k| / 2^k`).
    Turbulence,
}

/// Tile-stitching policy for `feTurbulence` (SVG `stitchTiles`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StitchTiles {
    /// Do not enforce periodicity across tile boundaries (`noStitch`).
    #[default]
    NoStitch,
    /// Adjust base frequency and wrap lattice coordinates so edges tile seamlessly (`stitch`).
    Stitch,
}

/// Parameters for SVG 1.1 `feTurbulence`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurbulenceParams {
    pub base_frequency_x: f64,
    pub base_frequency_y: f64,
    pub num_octaves: u32,
    pub seed: i32,
    pub stitch_tiles: StitchTiles,
    pub kind: TurbulenceType,
    /// Optional explicit tile width for `StitchTiles::Stitch` (defaults to output width).
    pub tile_width: Option<u32>,
    /// Optional explicit tile height for `StitchTiles::Stitch` (defaults to output height).
    pub tile_height: Option<u32>,
}

impl Default for TurbulenceParams {
    fn default() -> Self {
        Self {
            base_frequency_x: 0.05,
            base_frequency_y: 0.05,
            num_octaves: 3,
            seed: 0,
            stitch_tiles: StitchTiles::NoStitch,
            kind: TurbulenceType::FractalNoise,
            tile_width: None,
            tile_height: None,
        }
    }
}

impl TurbulenceParams {
    /// Construct isotropic `fractalNoise` parameters.
    #[inline]
    pub const fn fractal_noise(freq: f64, octaves: u32, seed: i32) -> Self {
        Self {
            base_frequency_x: freq,
            base_frequency_y: freq,
            num_octaves: octaves,
            seed,
            stitch_tiles: StitchTiles::NoStitch,
            kind: TurbulenceType::FractalNoise,
            tile_width: None,
            tile_height: None,
        }
    }

    /// Construct isotropic `turbulence` parameters.
    #[inline]
    pub const fn turbulence(freq: f64, octaves: u32, seed: i32) -> Self {
        Self {
            base_frequency_x: freq,
            base_frequency_y: freq,
            num_octaves: octaves,
            seed,
            stitch_tiles: StitchTiles::NoStitch,
            kind: TurbulenceType::Turbulence,
            tile_width: None,
            tile_height: None,
        }
    }

    /// Enable seamless tile stitching.
    #[inline]
    pub const fn with_stitch(mut self, stitch: StitchTiles) -> Self {
        self.stitch_tiles = stitch;
        self
    }
}

#[inline]
fn svg_setup_seed(seed: i32) -> i64 {
    let s = i64::from(seed);
    if s <= 0 {
        -(s % (RAND_M - 1)) + 1
    } else if s > RAND_M - 1 {
        RAND_M - 1
    } else {
        s
    }
}

#[inline]
fn svg_next_random(seed: i64) -> i64 {
    let mut result = RAND_A * (seed % RAND_Q) - RAND_R * (seed / RAND_Q);
    if result <= 0 {
        result += RAND_M;
    }
    result
}

#[inline]
fn s_curve(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp_f64(t: f64, a: f64, b: f64) -> f64 {
    a + t * (b - a)
}

/// Heap-allocated SVG 1.1 Perlin lattice tables (keeps stack frames tiny for `wasm32`).
struct SvgPerlinLattice {
    lattice_selector: Vec<usize>,
    /// Four channels × `(2 * B_SIZE + 2)` 2D unit gradients.
    gradients: Vec<[f64; 2]>,
}

const LATTICE_LEN: usize = B_SIZE * 2 + 2;

impl SvgPerlinLattice {
    fn new(seed: i32) -> Self {
        let mut rng = svg_setup_seed(seed);
        let mut lattice_selector = vec![0usize; LATTICE_LEN];
        let mut gradients = vec![[0.0_f64; 2]; 4 * LATTICE_LEN];

        let b_i64 = B_SIZE as i64;
        let two_b_i64 = (2 * B_SIZE) as i64;
        let b_f64 = B_SIZE as f64;

        for k in 0..B_SIZE {
            lattice_selector[k] = k;
            for ch in 0..4 {
                rng = svg_next_random(rng);
                let gx = ((rng % two_b_i64) - b_i64) as f64 / b_f64;
                rng = svg_next_random(rng);
                let gy = ((rng % two_b_i64) - b_i64) as f64 / b_f64;
                let len = (gx * gx + gy * gy).sqrt();
                let grad = if len > 1e-12 {
                    [gx / len, gy / len]
                } else {
                    [1.0, 0.0]
                };
                gradients[ch * LATTICE_LEN + k] = grad;
            }
        }

        for i in (1..B_SIZE).rev() {
            rng = svg_next_random(rng);
            let j = (rng as usize) % B_SIZE;
            lattice_selector.swap(i, j);
        }

        for i in 0..(B_SIZE + 2) {
            lattice_selector[B_SIZE + i] = lattice_selector[i];
            for ch in 0..4 {
                gradients[ch * LATTICE_LEN + B_SIZE + i] = gradients[ch * LATTICE_LEN + i];
            }
        }

        Self {
            lattice_selector,
            gradients,
        }
    }

    #[inline]
    fn noise2_all_channels(&self, vx: f64, vy: f64, stitch: Option<(i32, i32)>) -> [f64; 4] {
        let tx = vx + f64::from(PERLIN_N);
        let tx_floor = tx.floor();
        let mut bx0 = tx_floor as i32;
        let mut bx1 = bx0 + 1;
        let rx0 = tx - tx_floor;
        let rx1 = rx0 - 1.0;

        let ty = vy + f64::from(PERLIN_N);
        let ty_floor = ty.floor();
        let mut by0 = ty_floor as i32;
        let mut by1 = by0 + 1;
        let ry0 = ty - ty_floor;
        let ry1 = ry0 - 1.0;

        if let Some((period_x, period_y)) = stitch {
            if period_x > 0 {
                bx0 = PERLIN_N + (bx0 - PERLIN_N).rem_euclid(period_x);
                bx1 = PERLIN_N + (bx1 - PERLIN_N).rem_euclid(period_x);
            }
            if period_y > 0 {
                by0 = PERLIN_N + (by0 - PERLIN_N).rem_euclid(period_y);
                by1 = PERLIN_N + (by1 - PERLIN_N).rem_euclid(period_y);
            }
        }

        let i = self.lattice_selector[(bx0 as usize) & BM];
        let j = self.lattice_selector[(bx1 as usize) & BM];
        let by0_u = (by0 as usize) & BM;
        let by1_u = (by1 as usize) & BM;

        let b00 = self.lattice_selector[i + by0_u];
        let b10 = self.lattice_selector[j + by0_u];
        let b01 = self.lattice_selector[i + by1_u];
        let b11 = self.lattice_selector[j + by1_u];

        let sx = s_curve(rx0);
        let sy = s_curve(ry0);

        let mut out = [0.0_f64; 4];
        for (ch, slot) in out.iter_mut().enumerate() {
            let base = ch * LATTICE_LEN;
            let q00 = self.gradients[base + b00];
            let u0 = rx0 * q00[0] + ry0 * q00[1];
            let q10 = self.gradients[base + b10];
            let v0 = rx1 * q10[0] + ry0 * q10[1];
            let a = lerp_f64(sx, u0, v0);

            let q01 = self.gradients[base + b01];
            let u1 = rx0 * q01[0] + ry1 * q01[1];
            let q11 = self.gradients[base + b11];
            let v1 = rx1 * q11[0] + ry1 * q11[1];
            let b = lerp_f64(sx, u1, v1);

            *slot = lerp_f64(sy, a, b);
        }
        out
    }
}

/// Adjust base frequency along one axis per SVG 1.1 Section 15.24 for seamless `stitchTiles`.
fn adjust_stitch_frequency(freq: f64, tile_extent: f64) -> (f64, i32) {
    if !freq.is_finite() || freq <= 0.0 || tile_extent <= 0.0 {
        return (0.0, 0);
    }
    let scaled = tile_extent * freq;
    let n_lo = scaled.floor();
    let n_hi = scaled.ceil().max(1.0);
    let adj = if n_lo >= 1.0 {
        let lo = n_lo / tile_extent;
        let hi = n_hi / tile_extent;
        if freq / lo < hi / freq { lo } else { hi }
    } else {
        n_hi / tile_extent
    };
    let period = (adj * tile_extent + 0.5).floor().max(1.0) as i32;
    (adj, period)
}

/// Generate a deterministic SVG 1.1 `feTurbulence` RGBA8 image of dimensions `(width, height)`.
///
/// Supports both `FractalNoise` and `Turbulence`, arbitrary `num_octaves`, independent X/Y
/// base frequencies, and exact periodic `StitchTiles::Stitch`. Output is returned in
/// [`AlphaMode::Straight`] (where all 4 RGBA channels carry independent deterministic Perlin noise).
pub fn fe_turbulence(
    width: u32,
    height: u32,
    params: &TurbulenceParams,
) -> FilterResult<RgbaImageBuf> {
    let pixels = validate_filter_dimensions(width, height)?;
    let octaves = params.num_octaves.clamp(1, 16);

    let mut bf_x = if params.base_frequency_x.is_finite() && params.base_frequency_x > 0.0 {
        params.base_frequency_x
    } else {
        0.0
    };
    let mut bf_y = if params.base_frequency_y.is_finite() && params.base_frequency_y > 0.0 {
        params.base_frequency_y
    } else {
        0.0
    };

    let init_stitch = if params.stitch_tiles == StitchTiles::Stitch {
        let tw = f64::from(params.tile_width.unwrap_or(width).max(1));
        let th = f64::from(params.tile_height.unwrap_or(height).max(1));
        let (ax, px) = adjust_stitch_frequency(bf_x, tw);
        let (ay, py) = adjust_stitch_frequency(bf_y, th);
        bf_x = ax;
        bf_y = ay;
        Some((px, py))
    } else {
        None
    };

    let lattice = SvgPerlinLattice::new(params.seed);
    let mut data = vec![0u8; pixels * 4];
    let w = width as usize;
    let h = height as usize;

    for y in 0..h {
        let yf = y as f64;
        let row_off = y * w;
        for x in 0..w {
            let xf = x as f64;
            let mut sum = [0.0_f64; 4];
            let mut vx = xf * bf_x;
            let mut vy = yf * bf_y;
            let mut ratio = 1.0_f64;
            let mut cur_stitch = init_stitch;

            for _ in 0..octaves {
                let n = lattice.noise2_all_channels(vx, vy, cur_stitch);
                let inv_ratio = 1.0 / ratio;
                match params.kind {
                    TurbulenceType::FractalNoise => {
                        sum[0] += n[0] * inv_ratio;
                        sum[1] += n[1] * inv_ratio;
                        sum[2] += n[2] * inv_ratio;
                        sum[3] += n[3] * inv_ratio;
                    }
                    TurbulenceType::Turbulence => {
                        sum[0] += n[0].abs() * inv_ratio;
                        sum[1] += n[1].abs() * inv_ratio;
                        sum[2] += n[2].abs() * inv_ratio;
                        sum[3] += n[3].abs() * inv_ratio;
                    }
                }
                vx *= 2.0;
                vy *= 2.0;
                ratio *= 2.0;
                if let Some((px, py)) = cur_stitch {
                    cur_stitch = Some((px.saturating_mul(2), py.saturating_mul(2)));
                }
            }

            let off = (row_off + x) * 4;
            for c in 0..4 {
                let v = match params.kind {
                    TurbulenceType::FractalNoise => (sum[c] * 0.5 + 0.5) as f32,
                    TurbulenceType::Turbulence => sum[c] as f32,
                };
                data[off + c] = clamp_u8_unit(v);
            }
        }
    }

    Ok(RgbaImageBuf {
        width,
        height,
        data,
        alpha_mode: AlphaMode::Straight,
    })
}

// ---------------------------------------------------------------------------
// Deterministic 2D OpenSimplex-style value/gradient noise & paper grain
// ---------------------------------------------------------------------------

/// Deterministic SplitMix64 mixer for zero-dependency hash/PRNG seeding.
#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic pure-Rust 2D OpenSimplex-style gradient and quintic value noise generator.
#[derive(Debug, Clone)]
pub struct OpenSimplex2D {
    perm: [u8; 512],
    grads: [[f64; 2]; 16],
}

impl OpenSimplex2D {
    /// Construct a deterministic generator seeded by `seed`.
    pub fn new(seed: u64) -> Self {
        let mut p = [0u8; 256];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = i as u8;
        }
        let mut state = seed;
        for i in (1..256).rev() {
            state = splitmix64(state);
            let j = (state as usize) % (i + 1);
            p.swap(i, j);
        }
        let mut perm = [0u8; 512];
        perm[..256].copy_from_slice(&p);
        perm[256..].copy_from_slice(&p);

        let mut grads = [[0.0_f64; 2]; 16];
        for (k, g) in grads.iter_mut().enumerate() {
            let angle = (k as f64) * (TAU / 16.0);
            *g = [angle.cos(), angle.sin()];
        }

        Self { perm, grads }
    }

    #[inline]
    fn hash2(&self, ix: i32, iy: i32) -> usize {
        let x = (ix & 255) as usize;
        let y = (iy & 255) as usize;
        self.perm[x + self.perm[y] as usize] as usize
    }

    /// Evaluate smooth 2D OpenSimplex-style skewed-lattice gradient noise in `[-1.0, 1.0]`.
    pub fn noise_2d(&self, x: f64, y: f64) -> f64 {
        // 2D equilateral triangle simplex skew & unskew constants.
        const F2: f64 = 0.366_025_403_784_438_6; // 0.5 * (sqrt(3) - 1)
        const G2: f64 = 0.211_324_865_405_187_13; // (3 - sqrt(3)) / 6

        let s = (x + y) * F2;
        let i = (x + s).floor() as i32;
        let j = (y + s).floor() as i32;
        let t = f64::from(i + j) * G2;
        let x0 = x - (f64::from(i) - t);
        let y0 = y - (f64::from(j) - t);

        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };

        let x1 = x0 - f64::from(i1) + G2;
        let y1 = y0 - f64::from(j1) + G2;
        let x2 = x0 - 1.0 + 2.0 * G2;
        let y2 = y0 - 1.0 + 2.0 * G2;

        let contrib = |dx: f64, dy: f64, gx_i: i32, gy_i: i32| -> f64 {
            let attn = 0.5 - dx * dx - dy * dy;
            if attn <= 0.0 {
                0.0
            } else {
                let a2 = attn * attn;
                let g = self.grads[self.hash2(gx_i, gy_i) & 15];
                a2 * a2 * (g[0] * dx + g[1] * dy)
            }
        };

        let n0 = contrib(x0, y0, i, j);
        let n1 = contrib(x1, y1, i + i1, j + j1);
        let n2 = contrib(x2, y2, i + 1, j + 1);

        // Normalize into [-1.0, 1.0].
        (70.0 * (n0 + n1 + n2)).clamp(-1.0, 1.0)
    }

    /// Evaluate smooth C2 quintic 2D value noise in `[0.0, 1.0]` (ideal for fine film/paper grain).
    pub fn value_noise_2d(&self, x: f64, y: f64) -> f64 {
        let xi = x.floor() as i32;
        let yi = y.floor() as i32;
        let xf = x - f64::from(xi);
        let yf = y - f64::from(yi);

        let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let u = fade(xf);
        let v = fade(yf);

        let inv255 = 1.0 / 255.0;
        let v00 = self.hash2(xi, yi) as f64 * inv255;
        let v10 = self.hash2(xi + 1, yi) as f64 * inv255;
        let v01 = self.hash2(xi, yi + 1) as f64 * inv255;
        let v11 = self.hash2(xi + 1, yi + 1) as f64 * inv255;

        let nx0 = lerp_f64(u, v00, v10);
        let nx1 = lerp_f64(u, v01, v11);
        lerp_f64(v, nx0, nx1)
    }

    /// Fractional Brownian Motion (fBM) summing `octaves` of [`Self::noise_2d`] normalized to `[-1.0, 1.0]`.
    pub fn fbm_2d(&self, x: f64, y: f64, octaves: u32, lacunarity: f64, gain: f64) -> f64 {
        let mut amp = 1.0;
        let mut freq = 1.0;
        let mut sum = 0.0;
        let mut norm = 0.0;
        for _ in 0..octaves.clamp(1, 12) {
            sum += amp * self.noise_2d(x * freq, y * freq);
            norm += amp;
            freq *= lacunarity;
            amp *= gain;
        }
        if norm > 0.0 {
            (sum / norm).clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }

    /// Ridged multifractal noise in `[0.0, 1.0]` (`1 - |noise|`) for organic veins and paper fibers.
    pub fn ridged_2d(&self, x: f64, y: f64, octaves: u32, lacunarity: f64, gain: f64) -> f64 {
        let mut amp = 1.0;
        let mut freq = 1.0;
        let mut sum = 0.0;
        let mut norm = 0.0;
        for _ in 0..octaves.clamp(1, 12) {
            let r = 1.0 - self.noise_2d(x * freq, y * freq).abs();
            sum += amp * r * r;
            norm += amp;
            freq *= lacunarity;
            amp *= gain;
        }
        if norm > 0.0 {
            (sum / norm).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Domain-warped fBM in `[-1.0, 1.0]` for natural parchment mottling and organic marbling.
    pub fn warped_fbm_2d(&self, x: f64, y: f64, warp_strength: f64, octaves: u32) -> f64 {
        let wx = self.fbm_2d(x + 5.2, y + 1.3, 2, 2.0, 0.5);
        let wy = self.fbm_2d(x + 9.7, y + 6.4, 2, 2.0, 0.5);
        self.fbm_2d(
            x + warp_strength * wx,
            y + warp_strength * wy,
            octaves,
            2.0,
            0.5,
        )
    }
}

/// Curated procedural document paper & watermark grain presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GrainPreset {
    /// Subtle fine-fiber cotton stationery paper.
    #[default]
    FinePaper,
    /// Traditional horizontal laid-line writing paper.
    LaidPaper,
    /// Mottled warm aged parchment with subtle fiber veining.
    Parchment,
    /// High-frequency uniform security/watermark grain.
    WatermarkGrain,
    /// Orthogonal linen canvas weave texture.
    CanvasWeave,
    /// Anisotropic horizontal brushed metal sheen.
    BrushedMetal,
}

/// Parameters for procedural paper / watermark grain texture synthesis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GrainNoiseParams {
    pub preset: GrainPreset,
    pub seed: u64,
    /// Spatial frequency scale (`1.0` = default preset scale).
    pub scale: f32,
    /// Texture contrast / modulation strength in `[0.0, 1.0]`.
    pub intensity: f32,
    /// Base tint RGB color around which grain modulates (e.g. ivory `[250, 248, 242]`).
    pub base_color: [u8; 3],
    /// Constant output alpha (`0..=255`).
    pub alpha: u8,
}

impl Default for GrainNoiseParams {
    fn default() -> Self {
        Self::from_preset(GrainPreset::FinePaper, 42)
    }
}

impl GrainNoiseParams {
    /// Construct preset-tuned defaults for `preset` and `seed`.
    pub const fn from_preset(preset: GrainPreset, seed: u64) -> Self {
        let (scale, intensity, base_color) = match preset {
            GrainPreset::FinePaper => (1.0, 0.14, [252, 250, 245]),
            GrainPreset::LaidPaper => (1.0, 0.18, [250, 246, 236]),
            GrainPreset::Parchment => (1.0, 0.28, [242, 230, 204]),
            GrainPreset::WatermarkGrain => (1.0, 0.20, [245, 245, 248]),
            GrainPreset::CanvasWeave => (1.0, 0.24, [246, 243, 236]),
            GrainPreset::BrushedMetal => (1.0, 0.22, [224, 228, 234]),
        };
        Self {
            preset,
            seed,
            scale,
            intensity,
            base_color,
            alpha: 255,
        }
    }

    /// Override modulation intensity in `[0.0, 1.0]`.
    #[inline]
    pub const fn with_intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity;
        self
    }

    /// Override spatial scale factor.
    #[inline]
    pub const fn with_scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }
}

/// Generate a procedural paper / watermark grain texture using [`OpenSimplex2D`].
pub fn generate_grain_texture(
    width: u32,
    height: u32,
    params: &GrainNoiseParams,
) -> FilterResult<RgbaImageBuf> {
    let pixels = validate_filter_dimensions(width, height)?;
    let noise = OpenSimplex2D::new(params.seed);
    let scale = if params.scale.is_finite() && params.scale > 1e-4 {
        f64::from(params.scale)
    } else {
        1.0
    };
    let intensity = if params.intensity.is_finite() {
        f64::from(params.intensity.clamp(0.0, 1.0))
    } else {
        0.15
    };
    let base = [
        f64::from(params.base_color[0]) / 255.0,
        f64::from(params.base_color[1]) / 255.0,
        f64::from(params.base_color[2]) / 255.0,
    ];

    let mut data = vec![0u8; pixels * 4];
    let w = width as usize;
    let h = height as usize;

    for y in 0..h {
        let yf = y as f64 * scale;
        let row_off = y * w;
        for x in 0..w {
            let xf = x as f64 * scale;
            // Signed texture deviation in approximately [-1.0, 1.0].
            let delta = match params.preset {
                GrainPreset::FinePaper => {
                    let micro = noise.value_noise_2d(xf * 0.65, yf * 0.65) * 2.0 - 1.0;
                    let fibers = noise.fbm_2d(xf * 0.09, yf * 0.09, 3, 2.1, 0.5);
                    0.55 * micro + 0.45 * fibers
                }
                GrainPreset::LaidPaper => {
                    let laid_lines = ((yf * 0.85).sin()) * 0.45;
                    let chain_lines = ((xf * 0.045).sin()).powi(8) * 0.25;
                    let paper = noise.fbm_2d(xf * 0.12, yf * 0.12, 3, 2.0, 0.5) * 0.55;
                    (laid_lines + paper - chain_lines).clamp(-1.0, 1.0)
                }
                GrainPreset::Parchment => {
                    let mottle = noise.warped_fbm_2d(xf * 0.03, yf * 0.03, 1.25, 4);
                    let veins = (noise.ridged_2d(xf * 0.08, yf * 0.08, 3, 2.0, 0.5) - 0.5) * 0.8;
                    (0.70 * mottle + 0.30 * veins).clamp(-1.0, 1.0)
                }
                GrainPreset::WatermarkGrain => {
                    let fine = noise.value_noise_2d(xf * 1.15, yf * 1.15) * 2.0 - 1.0;
                    let med = noise.noise_2d(xf * 0.35, yf * 0.35);
                    0.75 * fine + 0.25 * med
                }
                GrainPreset::CanvasWeave => {
                    let warp = (xf * 0.95).sin();
                    let weft = (yf * 0.95).sin();
                    let weave = 0.5 * (warp * weft + 0.5 * (warp + weft));
                    let rough = noise.value_noise_2d(xf * 0.5, yf * 0.5) * 2.0 - 1.0;
                    (0.70 * weave + 0.30 * rough).clamp(-1.0, 1.0)
                }
                GrainPreset::BrushedMetal => {
                    // Strongly anisotropic horizontal streaks.
                    let streak = noise.fbm_2d(xf * 0.015, yf * 0.45, 4, 2.0, 0.55);
                    let sheen = (xf * 0.02 + yf * 0.01).sin() * 0.25;
                    (0.80 * streak + sheen).clamp(-1.0, 1.0)
                }
            };

            let mod_factor = 1.0 + delta * intensity * 0.5;
            let off = (row_off + x) * 4;
            data[off] = clamp_u8_unit((base[0] * mod_factor) as f32);
            data[off + 1] = clamp_u8_unit((base[1] * mod_factor) as f32);
            data[off + 2] = clamp_u8_unit((base[2] * mod_factor) as f32);
            data[off + 3] = params.alpha;
        }
    }

    Ok(RgbaImageBuf {
        width,
        height,
        data,
        alpha_mode: AlphaMode::Straight,
    })
}

/// Overlay a procedural paper/watermark grain texture onto `base` via soft multiplicative blending.
pub fn apply_paper_grain_overlay(
    base: &RgbaImageBuf,
    params: &GrainNoiseParams,
    strength: f32,
) -> FilterResult<RgbaImageBuf> {
    let grain = generate_grain_texture(base.width, base.height, params)?;
    let s = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let orig_mode = base.alpha_mode;
    let st = base.to_straight();
    let inv255 = 1.0_f32 / 255.0;
    let mut out_data = vec![0u8; st.data.len()];

    for ((b_px, g_px), o_px) in st
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(grain.data.as_chunks::<4>().0.iter())
        .zip(out_data.as_chunks_mut::<4>().0.iter_mut())
    {
        for c in 0..3 {
            let bc = f32::from(b_px[c]) * inv255;
            let gc = f32::from(g_px[c]) * inv255;
            let mult = bc * gc;
            let mixed = bc * (1.0 - s) + mult * s;
            o_px[c] = clamp_u8_unit(mixed);
        }
        o_px[3] = b_px[3];
    }

    let mut out = RgbaImageBuf {
        width: base.width,
        height: base.height,
        data: out_data,
        alpha_mode: AlphaMode::Straight,
    };
    out.convert_alpha_mode_in_place(orig_mode);
    Ok(out)
}

// ---------------------------------------------------------------------------
// SVG 1.1 Section 15.15 `feDisplacementMap`
// ---------------------------------------------------------------------------

/// RGBA channel selector for `feDisplacementMap` (`xChannelSelector` / `yChannelSelector`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChannelSelector {
    #[default]
    R = 0,
    G = 1,
    B = 2,
    A = 3,
}

/// Parameters for SVG 1.1 `feDisplacementMap`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplacementMapParams {
    /// Maximum pixel displacement range (`scale`).
    pub scale: f32,
    /// Channel of the displacement map driving horizontal displacement.
    pub x_channel: ChannelSelector,
    /// Channel of the displacement map driving vertical displacement.
    pub y_channel: ChannelSelector,
    /// Out-of-bounds sampling mode when displaced coordinates fall outside `input`.
    pub edge_mode: EdgeMode,
    /// Use bilinear interpolation (`true`, default) or nearest-neighbor (`false`).
    pub interpolate_bilinear: bool,
}

impl Default for DisplacementMapParams {
    fn default() -> Self {
        Self {
            scale: 10.0,
            x_channel: ChannelSelector::R,
            y_channel: ChannelSelector::G,
            edge_mode: EdgeMode::None,
            interpolate_bilinear: true,
        }
    }
}

/// Apply SVG 1.1 `feDisplacementMap`:
/// `P'(x, y) = P(x + scale * (XC(x, y) - 0.5), y + scale * (YC(x, y) - 0.5))`
///
/// Reads `map` in straight (non-premultiplied) RGBA per SVG 1.1 Section 15.15, and samples `input`
/// in premultiplied RGBA (bilinear by default) so semi-transparent edges displace cleanly without
/// dark halos.
pub fn fe_displacement_map(
    input: &RgbaImageBuf,
    map: &RgbaImageBuf,
    params: &DisplacementMapParams,
) -> FilterResult<RgbaImageBuf> {
    if input.width != map.width || input.height != map.height {
        return Err(FilterError::DimensionMismatch {
            expected_w: input.width,
            expected_h: input.height,
            actual_w: map.width,
            actual_h: map.height,
        });
    }
    if !params.scale.is_finite() || params.scale.abs() <= 1e-6 {
        return Ok(input.clone());
    }

    let orig_mode = input.alpha_mode;
    let src_pm = input.to_premultiplied();
    let map_straight = map.to_straight();
    let w = input.width as usize;
    let h = input.height as usize;
    let xc_idx = params.x_channel as usize;
    let yc_idx = params.y_channel as usize;
    let inv255 = 1.0_f32 / 255.0;

    let mut out_data = vec![0u8; src_pm.data.len()];
    for y in 0..h {
        let yf = y as f32;
        let row_off = y * w;
        for x in 0..w {
            let xf = x as f32;
            let off = (row_off + x) * 4;
            let xc = f32::from(map_straight.data[off + xc_idx]) * inv255;
            let yc = f32::from(map_straight.data[off + yc_idx]) * inv255;

            let sx = xf + params.scale * (xc - 0.5);
            let sy = yf + params.scale * (yc - 0.5);

            if params.interpolate_bilinear {
                let s = src_pm.sample_bilinear_f32(sx, sy, params.edge_mode);
                let a = clamp_u8_255(s[3]);
                out_data[off] = clamp_u8_255(s[0]).min(a);
                out_data[off + 1] = clamp_u8_255(s[1]).min(a);
                out_data[off + 2] = clamp_u8_255(s[2]).min(a);
                out_data[off + 3] = a;
            } else {
                let px = src_pm.sample_edge(sx.round() as i32, sy.round() as i32, params.edge_mode);
                out_data[off..off + 4].copy_from_slice(&px);
            }
        }
    }

    let mut out = RgbaImageBuf {
        width: input.width,
        height: input.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(orig_mode);
    Ok(out)
}

// ---------------------------------------------------------------------------
// SVG 1.1 Section 15.23 `feTile` Pattern Repeater
// ---------------------------------------------------------------------------

/// Tiling symmetry mode for [`fe_tile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TileMode {
    /// Standard periodic repetition (`feTile`).
    #[default]
    Repeat,
    /// Mirror horizontally on alternating columns.
    MirrorX,
    /// Mirror vertically on alternating rows.
    MirrorY,
    /// Mirror both horizontally and vertically on alternating tiles.
    MirrorXY,
}

/// Parameters specifying the source tile rectangle and repeat mode for [`fe_tile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileParams {
    pub tile_x: u32,
    pub tile_y: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub mode: TileMode,
}

impl TileParams {
    /// Tile the full source image of dimensions `(width, height)`.
    #[inline]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            tile_x: 0,
            tile_y: 0,
            tile_width: width,
            tile_height: height,
            mode: TileMode::Repeat,
        }
    }

    /// Tile a sub-rectangle `(x, y, w, h)` using [`TileMode::Repeat`].
    #[inline]
    pub const fn rect(tile_x: u32, tile_y: u32, tile_width: u32, tile_height: u32) -> Self {
        Self {
            tile_x,
            tile_y,
            tile_width,
            tile_height,
            mode: TileMode::Repeat,
        }
    }

    /// Override the [`TileMode`].
    #[inline]
    pub const fn with_mode(mut self, mode: TileMode) -> Self {
        self.mode = mode;
        self
    }
}

#[inline]
fn map_tile_coord(coord: usize, tile_len: usize, mirror: bool) -> usize {
    if tile_len <= 1 {
        return 0;
    }
    let tile_idx = coord / tile_len;
    let rem = coord % tile_len;
    if mirror && !tile_idx.is_multiple_of(2) {
        tile_len - 1 - rem
    } else {
        rem
    }
}

/// Repeat a tile sub-rectangle of `src` across an output image of `(out_width, out_height)` (`feTile`).
pub fn fe_tile(
    src: &RgbaImageBuf,
    out_width: u32,
    out_height: u32,
    params: &TileParams,
) -> FilterResult<RgbaImageBuf> {
    let pixels = validate_filter_dimensions(out_width, out_height)?;
    let tw = if params.tile_width == 0 {
        src.width
    } else {
        params.tile_width
    } as usize;
    let th = if params.tile_height == 0 {
        src.height
    } else {
        params.tile_height
    } as usize;

    let mirror_x = matches!(params.mode, TileMode::MirrorX | TileMode::MirrorXY);
    let mirror_y = matches!(params.mode, TileMode::MirrorY | TileMode::MirrorXY);

    let src_w = src.width as usize;
    let src_h = src.height as usize;
    let out_w = out_width as usize;
    let out_h = out_height as usize;
    let ox = params.tile_x as usize;
    let oy = params.tile_y as usize;

    let mut data = vec![0u8; pixels * 4];
    for y in 0..out_h {
        let ty = oy + map_tile_coord(y, th, mirror_y);
        let sy_opt = resolve_coord(ty as i32, src_h as i32, EdgeMode::None);
        let Some(sy) = sy_opt else {
            continue;
        };
        let src_row = sy * src_w;
        let dst_row = y * out_w;
        for x in 0..out_w {
            let tx = ox + map_tile_coord(x, tw, mirror_x);
            if let Some(sx) = resolve_coord(tx as i32, src_w as i32, EdgeMode::None) {
                let s_off = (src_row + sx) * 4;
                let d_off = (dst_row + x) * 4;
                data[d_off..d_off + 4].copy_from_slice(&src.data[s_off..s_off + 4]);
            }
        }
    }

    Ok(RgbaImageBuf {
        width: out_width,
        height: out_height,
        data,
        alpha_mode: src.alpha_mode,
    })
}
