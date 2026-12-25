//! Fast separable Van Herk / Gil-Werman `O(1)`-per-pixel `feMorphology`, SVG 1.1
//! `feDiffuseLighting` & `feSpecularLighting` alpha height-field bump-map lighting,
//! 16-mode W3C `feBlend`, `feComposite` (`Over`/`In`/`Out`/`Atop`/`Xor`/`Lighter`/`Arithmetic`),
//! and `feMerge`.

use crate::paint::BlendMode;

use super::{AlphaMode, FilterError, FilterResult, RgbaImageBuf, clamp_u8_unit};

/// Operator for `feMorphology` (SVG 1.1 Section 15.20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MorphologyOperator {
    /// Morphological erosion (local minimum over `(2*rx + 1) × (2*ry + 1)`).
    #[default]
    Erode,
    /// Morphological dilation (local maximum over `(2*rx + 1) × (2*ry + 1)`).
    Dilate,
}

/// Parameters for `feMorphology` with independent horizontal and vertical radii.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MorphologyParams {
    pub operator: MorphologyOperator,
    pub radius_x: u32,
    pub radius_y: u32,
}

impl Default for MorphologyParams {
    fn default() -> Self {
        Self {
            operator: MorphologyOperator::Dilate,
            radius_x: 1,
            radius_y: 1,
        }
    }
}

impl MorphologyParams {
    /// Construct isotropic dilation with radius `r`.
    #[inline]
    pub const fn dilate(r: u32) -> Self {
        Self {
            operator: MorphologyOperator::Dilate,
            radius_x: r,
            radius_y: r,
        }
    }

    /// Construct isotropic erosion with radius `r`.
    #[inline]
    pub const fn erode(r: u32) -> Self {
        Self {
            operator: MorphologyOperator::Erode,
            radius_x: r,
            radius_y: r,
        }
    }

    /// Construct anisotropic morphology with independent `(rx, ry)`.
    #[inline]
    pub const fn new(operator: MorphologyOperator, radius_x: u32, radius_y: u32) -> Self {
        Self {
            operator,
            radius_x,
            radius_y,
        }
    }
}

/// Reusable scratch buffers for 1D Van Herk / Gil-Werman sliding min/max.
struct VanHerkScratch {
    pad: Vec<u8>,
    prefix: Vec<u8>,
    suffix: Vec<u8>,
}

impl VanHerkScratch {
    fn new() -> Self {
        Self {
            pad: Vec::new(),
            prefix: Vec::new(),
            suffix: Vec::new(),
        }
    }

    /// Compute the exact 1D sliding window minimum (`Erode`) or maximum (`Dilate`) of `input`
    /// over `[k - radius, k + radius]` (border-clamped) into `output` in strictly `O(1)`
    /// comparisons per sample (at most 3 comparisons/sample regardless of `radius`).
    fn run_1d(&mut self, input: &[u8], output: &mut [u8], radius: usize, op: MorphologyOperator) {
        let len = input.len();
        if len == 0 {
            return;
        }
        if radius == 0 || len == 1 {
            output.copy_from_slice(input);
            return;
        }

        let win = 2 * radius + 1;
        let min_len = len + 2 * radius;
        let n_pad = min_len.div_ceil(win) * win;

        self.pad.resize(n_pad, 0);
        self.prefix.resize(n_pad, 0);
        self.suffix.resize(n_pad, 0);

        // Edge-replicated padding preserves exact clamped-border min/max because
        // `min(S ∪ {x}) == min(S)` and `max(S ∪ {x}) == max(S)` for any `x ∈ S`.
        let first = input[0];
        let last = input[len - 1];
        self.pad[..radius].fill(first);
        self.pad[radius..radius + len].copy_from_slice(input);
        self.pad[radius + len..n_pad].fill(last);

        let num_blocks = n_pad / win;
        match op {
            MorphologyOperator::Dilate => {
                for b in 0..num_blocks {
                    let start = b * win;
                    let end = start + win - 1;
                    let mut p_acc = self.pad[start];
                    self.prefix[start] = p_acc;
                    for i in (start + 1)..=end {
                        p_acc = p_acc.max(self.pad[i]);
                        self.prefix[i] = p_acc;
                    }
                    let mut s_acc = self.pad[end];
                    self.suffix[end] = s_acc;
                    for i in (start..end).rev() {
                        s_acc = s_acc.max(self.pad[i]);
                        self.suffix[i] = s_acc;
                    }
                }
                let span = 2 * radius;
                for (k, dst) in output.iter_mut().enumerate().take(len) {
                    *dst = self.suffix[k].max(self.prefix[k + span]);
                }
            }
            MorphologyOperator::Erode => {
                for b in 0..num_blocks {
                    let start = b * win;
                    let end = start + win - 1;
                    let mut p_acc = self.pad[start];
                    self.prefix[start] = p_acc;
                    for i in (start + 1)..=end {
                        p_acc = p_acc.min(self.pad[i]);
                        self.prefix[i] = p_acc;
                    }
                    let mut s_acc = self.pad[end];
                    self.suffix[end] = s_acc;
                    for i in (start..end).rev() {
                        s_acc = s_acc.min(self.pad[i]);
                        self.suffix[i] = s_acc;
                    }
                }
                let span = 2 * radius;
                for (k, dst) in output.iter_mut().enumerate().take(len) {
                    *dst = self.suffix[k].min(self.prefix[k + span]);
                }
            }
        }
    }
}

/// Apply separable Van Herk / Gil-Werman `O(1)`-per-pixel `feMorphology` (`Dilate` / `Erode`)
/// with independent horizontal (`rx`) and vertical (`ry`) radii.
///
/// Operates in premultiplied RGBA8 space per SVG 1.1 Section 15.20 (which mathematically preserves
/// the premultiplied invariant `c <= a` under component-wise `min`/`max`).
pub fn fe_morphology(src: &RgbaImageBuf, params: &MorphologyParams) -> RgbaImageBuf {
    let rx = params.radius_x as usize;
    let ry = params.radius_y as usize;
    if rx == 0 && ry == 0 {
        return src.clone();
    }

    let orig_mode = src.alpha_mode;
    let pm = src.to_premultiplied();
    let w = pm.width as usize;
    let h = pm.height as usize;

    let mut scratch = VanHerkScratch::new();
    let mut temp = vec![0u8; pm.data.len()];

    // Horizontal pass.
    if rx > 0 {
        let mut line_in = vec![0u8; w];
        let mut line_out = vec![0u8; w];
        for y in 0..h {
            let row_off = y * w * 4;
            for c in 0..4 {
                for (x, slot) in line_in.iter_mut().enumerate() {
                    *slot = pm.data[row_off + x * 4 + c];
                }
                scratch.run_1d(&line_in, &mut line_out, rx, params.operator);
                for (x, &val) in line_out.iter().enumerate() {
                    temp[row_off + x * 4 + c] = val;
                }
            }
        }
    } else {
        temp.copy_from_slice(&pm.data);
    }

    // Vertical pass.
    let mut out_data = vec![0u8; pm.data.len()];
    if ry > 0 {
        let mut col_in = vec![0u8; h];
        let mut col_out = vec![0u8; h];
        for x in 0..w {
            for c in 0..4 {
                for (y, slot) in col_in.iter_mut().enumerate() {
                    *slot = temp[(y * w + x) * 4 + c];
                }
                scratch.run_1d(&col_in, &mut col_out, ry, params.operator);
                for (y, &val) in col_out.iter().enumerate() {
                    out_data[(y * w + x) * 4 + c] = val;
                }
            }
        }
    } else {
        out_data.copy_from_slice(&temp);
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(orig_mode);
    out
}

/// Direct `O(rx * ry)` brute-force 2D reference morphology for verification and testing.
pub fn morphology_brute_force(src: &RgbaImageBuf, params: &MorphologyParams) -> RgbaImageBuf {
    let rx = params.radius_x as i32;
    let ry = params.radius_y as i32;
    if rx == 0 && ry == 0 {
        return src.clone();
    }

    let orig_mode = src.alpha_mode;
    let pm = src.to_premultiplied();
    let w = pm.width as usize;
    let h = pm.height as usize;
    let w_max = w as i32 - 1;
    let h_max = h as i32 - 1;
    let mut out_data = vec![0u8; pm.data.len()];

    for y in 0..h {
        let yi = y as i32;
        let y0 = (yi - ry).max(0) as usize;
        let y1 = (yi + ry).min(h_max) as usize;
        for x in 0..w {
            let xi = x as i32;
            let x0 = (xi - rx).max(0) as usize;
            let x1 = (xi + rx).min(w_max) as usize;

            let mut acc = match params.operator {
                MorphologyOperator::Dilate => [0u8; 4],
                MorphologyOperator::Erode => [255u8; 4],
            };
            for sy in y0..=y1 {
                let row = sy * w;
                for sx in x0..=x1 {
                    let off = (row + sx) * 4;
                    match params.operator {
                        MorphologyOperator::Dilate => {
                            acc[0] = acc[0].max(pm.data[off]);
                            acc[1] = acc[1].max(pm.data[off + 1]);
                            acc[2] = acc[2].max(pm.data[off + 2]);
                            acc[3] = acc[3].max(pm.data[off + 3]);
                        }
                        MorphologyOperator::Erode => {
                            acc[0] = acc[0].min(pm.data[off]);
                            acc[1] = acc[1].min(pm.data[off + 1]);
                            acc[2] = acc[2].min(pm.data[off + 2]);
                            acc[3] = acc[3].min(pm.data[off + 3]);
                        }
                    }
                }
            }
            let dst_off = (y * w + x) * 4;
            out_data[dst_off..dst_off + 4].copy_from_slice(&acc);
        }
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(orig_mode);
    out
}

/// Morphological opening (`erode` followed by `dilate`) — removes isolated bright noise speckles.
pub fn morphological_open(src: &RgbaImageBuf, rx: u32, ry: u32) -> RgbaImageBuf {
    let eroded = fe_morphology(
        src,
        &MorphologyParams::new(MorphologyOperator::Erode, rx, ry),
    );
    fe_morphology(
        &eroded,
        &MorphologyParams::new(MorphologyOperator::Dilate, rx, ry),
    )
}

/// Morphological closing (`dilate` followed by `erode`) — fills small dark holes and gaps.
pub fn morphological_close(src: &RgbaImageBuf, rx: u32, ry: u32) -> RgbaImageBuf {
    let dilated = fe_morphology(
        src,
        &MorphologyParams::new(MorphologyOperator::Dilate, rx, ry),
    );
    fe_morphology(
        &dilated,
        &MorphologyParams::new(MorphologyOperator::Erode, rx, ry),
    )
}

/// Morphological gradient (`dilate(src) - erode(src)`) — extracts crisp object outlines.
pub fn morphological_gradient(src: &RgbaImageBuf, rx: u32, ry: u32) -> RgbaImageBuf {
    let dil = fe_morphology(
        src,
        &MorphologyParams::new(MorphologyOperator::Dilate, rx, ry),
    )
    .into_straight();
    let ero = fe_morphology(
        src,
        &MorphologyParams::new(MorphologyOperator::Erode, rx, ry),
    )
    .into_straight();

    let mut data = vec![0u8; dil.data.len()];
    for ((d_px, e_px), o_px) in dil
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(ero.data.as_chunks::<4>().0.iter())
        .zip(data.as_chunks_mut::<4>().0.iter_mut())
    {
        o_px[0] = d_px[0].saturating_sub(e_px[0]);
        o_px[1] = d_px[1].saturating_sub(e_px[1]);
        o_px[2] = d_px[2].saturating_sub(e_px[2]);
        o_px[3] = d_px[3];
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data,
        alpha_mode: AlphaMode::Straight,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// White top-hat transform (`src - open(src)`) — isolates small bright features.
pub fn morphological_top_hat(src: &RgbaImageBuf, rx: u32, ry: u32) -> RgbaImageBuf {
    let st = src.to_straight();
    let opened = morphological_open(&st, rx, ry).into_straight();
    let mut data = vec![0u8; st.data.len()];
    for ((s_px, o_px), d_px) in st
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(opened.data.as_chunks::<4>().0.iter())
        .zip(data.as_chunks_mut::<4>().0.iter_mut())
    {
        d_px[0] = s_px[0].saturating_sub(o_px[0]);
        d_px[1] = s_px[1].saturating_sub(o_px[1]);
        d_px[2] = s_px[2].saturating_sub(o_px[2]);
        d_px[3] = s_px[3];
    }
    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data,
        alpha_mode: AlphaMode::Straight,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Black-hat transform (`close(src) - src`) — isolates small dark features.
pub fn morphological_black_hat(src: &RgbaImageBuf, rx: u32, ry: u32) -> RgbaImageBuf {
    let st = src.to_straight();
    let closed = morphological_close(&st, rx, ry).into_straight();
    let mut data = vec![0u8; st.data.len()];
    for ((c_px, s_px), d_px) in closed
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(st.data.as_chunks::<4>().0.iter())
        .zip(data.as_chunks_mut::<4>().0.iter_mut())
    {
        d_px[0] = c_px[0].saturating_sub(s_px[0]);
        d_px[1] = c_px[1].saturating_sub(s_px[1]);
        d_px[2] = c_px[2].saturating_sub(s_px[2]);
        d_px[3] = s_px[3];
    }
    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data,
        alpha_mode: AlphaMode::Straight,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Light source definition for SVG 1.1 `feDiffuseLighting` and `feSpecularLighting`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LightSource {
    /// Infinite directional light (`feDistantLight`) parameterized by azimuth and elevation in degrees.
    DistantLight {
        azimuth_deg: f32,
        elevation_deg: f32,
    },
    /// Omnidirectional point light (`fePointLight`) at 3D coordinates `(x, y, z)`.
    PointLight { x: f32, y: f32, z: f32 },
    /// Focused cone spotlight (`feSpotLight`) at `(x, y, z)` aimed at `(points_at_x, points_at_y, points_at_z)`.
    SpotLight {
        x: f32,
        y: f32,
        z: f32,
        points_at_x: f32,
        points_at_y: f32,
        points_at_z: f32,
        specular_exponent: f32,
        limiting_cone_angle_deg: Option<f32>,
    },
}

impl Default for LightSource {
    fn default() -> Self {
        Self::DistantLight {
            azimuth_deg: 45.0,
            elevation_deg: 45.0,
        }
    }
}

impl LightSource {
    /// Compute unit light vector `L` from surface point `(px, py, pz)` toward the light and its
    /// spotlight attenuation factor in `[0.0, 1.0]`.
    #[inline]
    fn sample(&self, px: f32, py: f32, pz: f32) -> ([f32; 3], f32) {
        match *self {
            Self::DistantLight {
                azimuth_deg,
                elevation_deg,
            } => {
                let az = azimuth_deg.to_radians();
                let el = elevation_deg.to_radians();
                let cos_el = el.cos();
                ([az.cos() * cos_el, az.sin() * cos_el, el.sin()], 1.0)
            }
            Self::PointLight { x, y, z } => {
                let dx = x - px;
                let dy = y - py;
                let dz = z - pz;
                let len = (dx * dx + dy * dy + dz * dz).sqrt();
                if len <= 1e-9 {
                    ([0.0, 0.0, 1.0], 1.0)
                } else {
                    let inv = 1.0 / len;
                    ([dx * inv, dy * inv, dz * inv], 1.0)
                }
            }
            Self::SpotLight {
                x,
                y,
                z,
                points_at_x,
                points_at_y,
                points_at_z,
                specular_exponent,
                limiting_cone_angle_deg,
            } => {
                let dx = x - px;
                let dy = y - py;
                let dz = z - pz;
                let len = (dx * dx + dy * dy + dz * dz).sqrt();
                let l_vec = if len <= 1e-9 {
                    [0.0, 0.0, 1.0]
                } else {
                    let inv = 1.0 / len;
                    [dx * inv, dy * inv, dz * inv]
                };

                let sx = points_at_x - x;
                let sy = points_at_y - y;
                let sz = points_at_z - z;
                let s_len = (sx * sx + sy * sy + sz * sz).sqrt();
                if s_len <= 1e-9 {
                    return (l_vec, 0.0);
                }
                let s_inv = 1.0 / s_len;
                let s_vec = [sx * s_inv, sy * s_inv, sz * s_inv];

                // SVG 1.1 Section 15.14: `(-L) · S`
                let spot_dot = -(l_vec[0] * s_vec[0] + l_vec[1] * s_vec[1] + l_vec[2] * s_vec[2]);
                if spot_dot <= 0.0 {
                    return (l_vec, 0.0);
                }
                if let Some(limit_deg) = limiting_cone_angle_deg {
                    let cos_limit = limit_deg.abs().clamp(0.0, 180.0).to_radians().cos();
                    if spot_dot < cos_limit {
                        return (l_vec, 0.0);
                    }
                }
                let exp = specular_exponent.max(0.0);
                let intensity = spot_dot.powf(exp);
                (l_vec, intensity)
            }
        }
    }
}

/// Parameters for SVG 1.1 `feDiffuseLighting`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffuseLightingParams {
    /// Height-field Z scale factor (`surfaceScale`).
    pub surface_scale: f32,
    /// Lambertian diffuse reflection coefficient `kd >= 0` (`diffuseConstant`).
    pub diffuse_constant: f32,
    /// RGB light color (`lighting-color`).
    pub light_color: [u8; 3],
    /// Light source geometry.
    pub light: LightSource,
    /// Optional SVG `kernelUnitLength = (dx, dy)`.
    pub kernel_unit_length: Option<(f32, f32)>,
}

impl Default for DiffuseLightingParams {
    fn default() -> Self {
        Self {
            surface_scale: 1.0,
            diffuse_constant: 1.0,
            light_color: [255, 255, 255],
            light: LightSource::default(),
            kernel_unit_length: None,
        }
    }
}

/// Parameters for SVG 1.1 `feSpecularLighting`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpecularLightingParams {
    /// Height-field Z scale factor (`surfaceScale`).
    pub surface_scale: f32,
    /// Specular reflection coefficient `ks >= 0` (`specularConstant`).
    pub specular_constant: f32,
    /// Shininess exponent (`specularExponent`, SVG range `1.0..=128.0`).
    pub specular_exponent: f32,
    /// RGB light color (`lighting-color`).
    pub light_color: [u8; 3],
    /// Light source geometry.
    pub light: LightSource,
    /// Optional SVG `kernelUnitLength = (dx, dy)`.
    pub kernel_unit_length: Option<(f32, f32)>,
}

impl Default for SpecularLightingParams {
    fn default() -> Self {
        Self {
            surface_scale: 1.0,
            specular_constant: 1.0,
            specular_exponent: 20.0,
            light_color: [255, 255, 255],
            light: LightSource::default(),
            kernel_unit_length: None,
        }
    }
}

/// Helper encapsulating an alpha height field and Sobel surface-normal evaluation.
struct HeightField<'a> {
    alpha: &'a [f32],
    w: usize,
    h: usize,
    surface_scale: f32,
    inv_dx: f32,
    inv_dy: f32,
}

impl<'a> HeightField<'a> {
    /// Compute SVG 1.1 Section 15.14 Sobel surface normal `(nx, ny, nz)` at pixel `(x, y)`.
    #[inline]
    fn normal_at(&self, x: usize, y: usize) -> [f32; 3] {
        let w = self.w;
        let h = self.h;
        if w < 2 || h < 2 {
            return [0.0, 0.0, 1.0];
        }
        let a = |px: usize, py: usize| -> f32 { self.alpha[py * w + px] };

        let (gx, gy) = if x > 0 && x + 1 < w && y > 0 && y + 1 < h {
            // Interior 3×3 Sobel (factor 1/4).
            let nx = 0.25
                * (-a(x - 1, y - 1) + a(x + 1, y - 1) - 2.0 * a(x - 1, y) + 2.0 * a(x + 1, y)
                    - a(x - 1, y + 1)
                    + a(x + 1, y + 1));
            let ny = 0.25
                * (-a(x - 1, y - 1) - 2.0 * a(x, y - 1) - a(x + 1, y - 1)
                    + a(x - 1, y + 1)
                    + 2.0 * a(x, y + 1)
                    + a(x + 1, y + 1));
            (nx, ny)
        } else if x == 0 && y == 0 {
            // Top-left corner (factor 2/3).
            let f = 2.0 / 3.0;
            let nx = f * (-2.0 * a(0, 0) + 2.0 * a(1, 0) - a(0, 1) + a(1, 1));
            let ny = f * (-2.0 * a(0, 0) - a(1, 0) + 2.0 * a(0, 1) + a(1, 1));
            (nx, ny)
        } else if x + 1 == w && y == 0 {
            // Top-right corner (factor 2/3).
            let f = 2.0 / 3.0;
            let nx = f * (-2.0 * a(x - 1, 0) + 2.0 * a(x, 0) - a(x - 1, 1) + a(x, 1));
            let ny = f * (-a(x - 1, 0) - 2.0 * a(x, 0) + a(x - 1, 1) + 2.0 * a(x, 1));
            (nx, ny)
        } else if x == 0 && y + 1 == h {
            // Bottom-left corner (factor 2/3).
            let f = 2.0 / 3.0;
            let nx = f * (-a(0, y - 1) + a(1, y - 1) - 2.0 * a(0, y) + 2.0 * a(1, y));
            let ny = f * (-2.0 * a(0, y - 1) - a(1, y - 1) + 2.0 * a(0, y) + a(1, y));
            (nx, ny)
        } else if x + 1 == w && y + 1 == h {
            // Bottom-right corner (factor 2/3).
            let f = 2.0 / 3.0;
            let nx = f * (-a(x - 1, y - 1) + a(x, y - 1) - 2.0 * a(x - 1, y) + 2.0 * a(x, y));
            let ny = f * (-a(x - 1, y - 1) - 2.0 * a(x, y - 1) + a(x - 1, y) + 2.0 * a(x, y));
            (nx, ny)
        } else if y == 0 {
            // Top edge (fx = 1/3, fy = 1/2).
            let nx =
                (1.0 / 3.0) * (-2.0 * a(x - 1, 0) + 2.0 * a(x + 1, 0) - a(x - 1, 1) + a(x + 1, 1));
            let ny = 0.5
                * (-a(x - 1, 0) - 2.0 * a(x, 0) - a(x + 1, 0)
                    + a(x - 1, 1)
                    + 2.0 * a(x, 1)
                    + a(x + 1, 1));
            (nx, ny)
        } else if y + 1 == h {
            // Bottom edge (fx = 1/3, fy = 1/2).
            let nx = (1.0 / 3.0)
                * (-a(x - 1, y - 1) + a(x + 1, y - 1) - 2.0 * a(x - 1, y) + 2.0 * a(x + 1, y));
            let ny = 0.5
                * (-a(x - 1, y - 1) - 2.0 * a(x, y - 1) - a(x + 1, y - 1)
                    + a(x - 1, y)
                    + 2.0 * a(x, y)
                    + a(x + 1, y));
            (nx, ny)
        } else if x == 0 {
            // Left edge (fx = 1/2, fy = 1/3).
            let nx = 0.5
                * (-a(0, y - 1) + a(1, y - 1) - 2.0 * a(0, y) + 2.0 * a(1, y) - a(0, y + 1)
                    + a(1, y + 1));
            let ny =
                (1.0 / 3.0) * (-2.0 * a(0, y - 1) - a(1, y - 1) + 2.0 * a(0, y + 1) + a(1, y + 1));
            (nx, ny)
        } else {
            // Right edge (fx = 1/2, fy = 1/3).
            let nx = 0.5
                * (-a(x - 1, y - 1) + a(x, y - 1) - 2.0 * a(x - 1, y) + 2.0 * a(x, y)
                    - a(x - 1, y + 1)
                    + a(x, y + 1));
            let ny = (1.0 / 3.0)
                * (-a(x - 1, y - 1) - 2.0 * a(x, y - 1) + a(x - 1, y + 1) + 2.0 * a(x, y + 1));
            (nx, ny)
        };

        let nx = -self.surface_scale * gx * self.inv_dx;
        let ny = -self.surface_scale * gy * self.inv_dy;
        let nz = 1.0_f32;
        let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt();
        [nx * inv_len, ny * inv_len, nz * inv_len]
    }
}

/// Extract normalized `[0.0, 1.0]` alpha height field from `src`.
fn extract_alpha_height_field(src: &RgbaImageBuf) -> Vec<f32> {
    let inv255 = 1.0_f32 / 255.0;
    let mut field = Vec::with_capacity(src.pixel_count());
    for px in src.data.as_chunks::<4>().0 {
        field.push(f32::from(px[3]) * inv255);
    }
    field
}

/// Render SVG 1.1 `feDiffuseLighting` from `src`'s alpha channel as a 3D bump-map height field.
///
/// Output pixels have `alpha = 255` (`1.0`) per SVG 1.1 Section 15.14.
pub fn fe_diffuse_lighting(src: &RgbaImageBuf, params: &DiffuseLightingParams) -> RgbaImageBuf {
    let w = src.width as usize;
    let h = src.height as usize;
    let height_field = extract_alpha_height_field(src);

    let (dx, dy) = params.kernel_unit_length.unwrap_or((1.0, 1.0));
    let inv_dx = if dx.is_finite() && dx > 1e-6 {
        1.0 / dx
    } else {
        1.0
    };
    let inv_dy = if dy.is_finite() && dy > 1e-6 {
        1.0 / dy
    } else {
        1.0
    };
    let kd = if params.diffuse_constant.is_finite() {
        params.diffuse_constant.max(0.0)
    } else {
        1.0
    };
    let scale = if params.surface_scale.is_finite() {
        params.surface_scale
    } else {
        1.0
    };

    let lr = f32::from(params.light_color[0]) / 255.0;
    let lg = f32::from(params.light_color[1]) / 255.0;
    let lb = f32::from(params.light_color[2]) / 255.0;

    let field = HeightField {
        alpha: &height_field,
        w,
        h,
        surface_scale: scale,
        inv_dx,
        inv_dy,
    };

    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        let py = y as f32;
        for x in 0..w {
            let px = x as f32;
            let idx = y * w + x;
            let pz = scale * height_field[idx];
            let n = field.normal_at(x, y);
            let (l_vec, atten) = params.light.sample(px, py, pz);
            let ndotl = (n[0] * l_vec[0] + n[1] * l_vec[1] + n[2] * l_vec[2]).max(0.0);
            let factor = kd * ndotl * atten;

            let off = idx * 4;
            data[off] = clamp_u8_unit(factor * lr);
            data[off + 1] = clamp_u8_unit(factor * lg);
            data[off + 2] = clamp_u8_unit(factor * lb);
            data[off + 3] = 255;
        }
    }

    RgbaImageBuf {
        width: src.width,
        height: src.height,
        data,
        alpha_mode: src.alpha_mode,
    }
}

/// Render SVG 1.1 `feSpecularLighting` from `src`'s alpha channel using Blinn-Phong half-vector
/// shading (`H = normalize(L + (0, 0, 1))`, `S_a = max(S_r, S_g, S_b)`).
pub fn fe_specular_lighting(src: &RgbaImageBuf, params: &SpecularLightingParams) -> RgbaImageBuf {
    let w = src.width as usize;
    let h = src.height as usize;
    let height_field = extract_alpha_height_field(src);

    let (dx, dy) = params.kernel_unit_length.unwrap_or((1.0, 1.0));
    let inv_dx = if dx.is_finite() && dx > 1e-6 {
        1.0 / dx
    } else {
        1.0
    };
    let inv_dy = if dy.is_finite() && dy > 1e-6 {
        1.0 / dy
    } else {
        1.0
    };
    let ks = if params.specular_constant.is_finite() {
        params.specular_constant.max(0.0)
    } else {
        1.0
    };
    let exp = if params.specular_exponent.is_finite() {
        params.specular_exponent.clamp(1.0, 128.0)
    } else {
        20.0
    };
    let scale = if params.surface_scale.is_finite() {
        params.surface_scale
    } else {
        1.0
    };

    let lr = f32::from(params.light_color[0]) / 255.0;
    let lg = f32::from(params.light_color[1]) / 255.0;
    let lb = f32::from(params.light_color[2]) / 255.0;

    let field = HeightField {
        alpha: &height_field,
        w,
        h,
        surface_scale: scale,
        inv_dx,
        inv_dy,
    };

    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        let py = y as f32;
        for x in 0..w {
            let px = x as f32;
            let idx = y * w + x;
            let pz = scale * height_field[idx];
            let n = field.normal_at(x, y);
            let (l_vec, atten) = params.light.sample(px, py, pz);

            // Half-vector `H = normalize(L + E)` with orthographic eye `E = (0, 0, 1)`.
            let hx = l_vec[0];
            let hy = l_vec[1];
            let hz = l_vec[2] + 1.0;
            let h_len = (hx * hx + hy * hy + hz * hz).sqrt();
            let ndoth = if h_len > 1e-9 {
                let inv_h = 1.0 / h_len;
                ((n[0] * hx + n[1] * hy + n[2] * hz) * inv_h).max(0.0)
            } else {
                0.0
            };

            let spec = ks * ndoth.powf(exp) * atten;
            let sr = (spec * lr).clamp(0.0, 1.0);
            let sg = (spec * lg).clamp(0.0, 1.0);
            let sb = (spec * lb).clamp(0.0, 1.0);
            let sa = sr.max(sg).max(sb);

            let off = idx * 4;
            data[off] = clamp_u8_unit(sr);
            data[off + 1] = clamp_u8_unit(sg);
            data[off + 2] = clamp_u8_unit(sb);
            data[off + 3] = clamp_u8_unit(sa);
        }
    }

    // SVG 1.1 specular output satisfies `sr, sg, sb <= sa`, i.e., valid premultiplied RGBA.
    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Export a tangent-space normal map visualization (`(N * 0.5 + 0.5) * 255`) derived from `src`'s
/// alpha height field.
pub fn extract_normal_map(src: &RgbaImageBuf, surface_scale: f32) -> RgbaImageBuf {
    let w = src.width as usize;
    let h = src.height as usize;
    let height_field = extract_alpha_height_field(src);
    let field = HeightField {
        alpha: &height_field,
        w,
        h,
        surface_scale,
        inv_dx: 1.0,
        inv_dy: 1.0,
    };
    let mut data = vec![0u8; w * h * 4];

    for y in 0..h {
        for x in 0..w {
            let n = field.normal_at(x, y);
            let off = (y * w + x) * 4;
            data[off] = clamp_u8_unit(n[0] * 0.5 + 0.5);
            data[off + 1] = clamp_u8_unit(n[1] * 0.5 + 0.5);
            data[off + 2] = clamp_u8_unit(n[2] * 0.5 + 0.5);
            data[off + 3] = 255;
        }
    }

    RgbaImageBuf {
        width: src.width,
        height: src.height,
        data,
        alpha_mode: src.alpha_mode,
    }
}

/// Complete 16-mode W3C Compositing & Blending Level 1 `feBlend` modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FeBlendMode {
    #[default]
    Normal,
    Multiply,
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
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl From<BlendMode> for FeBlendMode {
    fn from(mode: BlendMode) -> Self {
        match mode {
            BlendMode::Normal => Self::Normal,
            BlendMode::Multiply => Self::Multiply,
            BlendMode::Screen => Self::Screen,
            BlendMode::Overlay => Self::Overlay,
            BlendMode::Darken => Self::Darken,
            BlendMode::Lighten => Self::Lighten,
            BlendMode::ColorDodge => Self::ColorDodge,
            BlendMode::ColorBurn => Self::ColorBurn,
            BlendMode::HardLight => Self::HardLight,
            BlendMode::SoftLight => Self::SoftLight,
            BlendMode::Difference => Self::Difference,
            BlendMode::Exclusion => Self::Exclusion,
        }
    }
}

#[inline]
fn blend_separable_channel(cb: f32, cs: f32, mode: FeBlendMode) -> f32 {
    match mode {
        FeBlendMode::Normal => cs,
        FeBlendMode::Multiply => cb * cs,
        FeBlendMode::Screen => cb + cs - cb * cs,
        FeBlendMode::Overlay => {
            if cb <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        FeBlendMode::Darken => cb.min(cs),
        FeBlendMode::Lighten => cb.max(cs),
        FeBlendMode::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        FeBlendMode::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        FeBlendMode::HardLight => {
            if cs <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        FeBlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        FeBlendMode::Difference => (cb - cs).abs(),
        FeBlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
        FeBlendMode::Hue
        | FeBlendMode::Saturation
        | FeBlendMode::Color
        | FeBlendMode::Luminosity => cs,
    }
}

/// W3C Compositing Level 1 non-separable luminance (`0.3*R + 0.59*G + 0.11*B`).
#[inline]
fn w3c_lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

/// W3C Compositing Level 1 `ClipColor(C)`.
#[inline]
fn w3c_clip_color(mut c: [f32; 3]) -> [f32; 3] {
    let l = w3c_lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if n < 0.0 && (l - n).abs() > 1e-7 {
        let scale = l / (l - n);
        c[0] = l + (c[0] - l) * scale;
        c[1] = l + (c[1] - l) * scale;
        c[2] = l + (c[2] - l) * scale;
    }
    if x > 1.0 && (x - l).abs() > 1e-7 {
        let scale = (1.0 - l) / (x - l);
        c[0] = l + (c[0] - l) * scale;
        c[1] = l + (c[1] - l) * scale;
        c[2] = l + (c[2] - l) * scale;
    }
    [
        c[0].clamp(0.0, 1.0),
        c[1].clamp(0.0, 1.0),
        c[2].clamp(0.0, 1.0),
    ]
}

/// W3C Compositing Level 1 `SetLum(C, l)`.
#[inline]
fn w3c_set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - w3c_lum(c);
    w3c_clip_color([c[0] + d, c[1] + d, c[2] + d])
}

/// W3C Compositing Level 1 `Sat(C) = max(C) - min(C)`.
#[inline]
fn w3c_sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

/// W3C Compositing Level 1 `SetSat(C, s)`.
#[inline]
fn w3c_set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let mut idx = [0usize, 1, 2];
    if c[idx[0]] > c[idx[1]] {
        idx.swap(0, 1);
    }
    if c[idx[1]] > c[idx[2]] {
        idx.swap(1, 2);
    }
    if c[idx[0]] > c[idx[1]] {
        idx.swap(0, 1);
    }
    let c_min = c[idx[0]];
    let c_mid = c[idx[1]];
    let c_max = c[idx[2]];

    let mut out = [0.0_f32; 3];
    if c_max > c_min {
        out[idx[1]] = ((c_mid - c_min) * s) / (c_max - c_min);
        out[idx[2]] = s;
    }
    out[idx[0]] = 0.0;
    out
}

/// Evaluate W3C `B(Cb, Cs)` for all 16 blend modes on straight RGB `[0.0, 1.0]` triplets.
#[inline]
fn blend_rgb(cb: [f32; 3], cs: [f32; 3], mode: FeBlendMode) -> [f32; 3] {
    match mode {
        FeBlendMode::Hue => w3c_set_lum(w3c_set_sat(cs, w3c_sat(cb)), w3c_lum(cb)),
        FeBlendMode::Saturation => w3c_set_lum(w3c_set_sat(cb, w3c_sat(cs)), w3c_lum(cb)),
        FeBlendMode::Color => w3c_set_lum(cs, w3c_lum(cb)),
        FeBlendMode::Luminosity => w3c_set_lum(cb, w3c_lum(cs)),
        _ => [
            blend_separable_channel(cb[0], cs[0], mode),
            blend_separable_channel(cb[1], cs[1], mode),
            blend_separable_channel(cb[2], cs[2], mode),
        ],
    }
}

/// Apply SVG / W3C `feBlend` combining source `in1` over backdrop `in2` with `mode`.
pub fn fe_blend(
    in1: &RgbaImageBuf,
    in2: &RgbaImageBuf,
    mode: FeBlendMode,
) -> FilterResult<RgbaImageBuf> {
    if in1.width != in2.width || in1.height != in2.height {
        return Err(FilterError::DimensionMismatch {
            expected_w: in1.width,
            expected_h: in1.height,
            actual_w: in2.width,
            actual_h: in2.height,
        });
    }

    let orig_mode = in1.alpha_mode;
    let src_pm = in1.to_premultiplied();
    let dst_pm = in2.to_premultiplied();
    let inv255 = 1.0_f32 / 255.0;
    let mut data = vec![0u8; src_pm.data.len()];

    for ((s_px, d_px), o_px) in src_pm
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst_pm.data.as_chunks::<4>().0.iter())
        .zip(data.as_chunks_mut::<4>().0.iter_mut())
    {
        let sa = f32::from(s_px[3]) * inv255;
        let da = f32::from(d_px[3]) * inv255;
        if sa <= 0.0 {
            o_px.copy_from_slice(d_px);
            continue;
        }
        if da <= 0.0 {
            o_px.copy_from_slice(s_px);
            continue;
        }

        let sr = f32::from(s_px[0]) * inv255;
        let sg = f32::from(s_px[1]) * inv255;
        let sb = f32::from(s_px[2]) * inv255;

        let dr = f32::from(d_px[0]) * inv255;
        let dg = f32::from(d_px[1]) * inv255;
        let db = f32::from(d_px[2]) * inv255;

        let cs = [
            (sr / sa).clamp(0.0, 1.0),
            (sg / sa).clamp(0.0, 1.0),
            (sb / sa).clamp(0.0, 1.0),
        ];
        let cb = [
            (dr / da).clamp(0.0, 1.0),
            (dg / da).clamp(0.0, 1.0),
            (db / da).clamp(0.0, 1.0),
        ];

        let b = blend_rgb(cb, cs, mode);
        let ar = (sa + da - sa * da).clamp(0.0, 1.0);
        let one_minus_sa = 1.0 - sa;
        let one_minus_da = 1.0 - da;
        let sa_da = sa * da;

        let out_r = (one_minus_sa * dr + one_minus_da * sr + sa_da * b[0]).clamp(0.0, ar);
        let out_g = (one_minus_sa * dg + one_minus_da * sg + sa_da * b[1]).clamp(0.0, ar);
        let out_b = (one_minus_sa * db + one_minus_da * sb + sa_da * b[2]).clamp(0.0, ar);

        o_px[0] = clamp_u8_unit(out_r);
        o_px[1] = clamp_u8_unit(out_g);
        o_px[2] = clamp_u8_unit(out_b);
        o_px[3] = clamp_u8_unit(ar);
    }

    let mut out = RgbaImageBuf {
        width: in1.width,
        height: in1.height,
        data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(orig_mode);
    Ok(out)
}

/// Compositing operator for SVG 1.1 `feComposite` (Section 15.12).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FeCompositeOp {
    /// Porter-Duff `in1` over `in2`: `in1 + in2 * (1 - a1)`.
    #[default]
    Over,
    /// Porter-Duff `in1` inside `in2`: `in1 * a2`.
    In,
    /// Porter-Duff `in1` outside `in2`: `in1 * (1 - a2)`.
    Out,
    /// Porter-Duff `in1` atop `in2`: `in1 * a2 + in2 * (1 - a1)`.
    Atop,
    /// Porter-Duff `in1` xor `in2`: `in1 * (1 - a2) + in2 * (1 - a1)`.
    Xor,
    /// Additive Porter-Duff Plus (`lighter`): `clamp(in1 + in2, 0, 1)`.
    Lighter,
    /// SVG 1.1 Arithmetic operator: `clamp(k1*i1*i2 + k2*i1 + k3*i2 + k4, 0, 1)`.
    Arithmetic { k1: f32, k2: f32, k3: f32, k4: f32 },
}

/// Apply SVG 1.1 `feComposite` combining `in1` and `in2` under `op`.
pub fn fe_composite(
    in1: &RgbaImageBuf,
    in2: &RgbaImageBuf,
    op: FeCompositeOp,
) -> FilterResult<RgbaImageBuf> {
    if in1.width != in2.width || in1.height != in2.height {
        return Err(FilterError::DimensionMismatch {
            expected_w: in1.width,
            expected_h: in1.height,
            actual_w: in2.width,
            actual_h: in2.height,
        });
    }

    let orig_mode = in1.alpha_mode;
    let p1 = in1.to_premultiplied();
    let p2 = in2.to_premultiplied();
    let inv255 = 1.0_f32 / 255.0;
    let mut data = vec![0u8; p1.data.len()];

    for ((s1, s2), dst) in p1
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(p2.data.as_chunks::<4>().0.iter())
        .zip(data.as_chunks_mut::<4>().0.iter_mut())
    {
        let i1 = [
            f32::from(s1[0]) * inv255,
            f32::from(s1[1]) * inv255,
            f32::from(s1[2]) * inv255,
            f32::from(s1[3]) * inv255,
        ];
        let i2 = [
            f32::from(s2[0]) * inv255,
            f32::from(s2[1]) * inv255,
            f32::from(s2[2]) * inv255,
            f32::from(s2[3]) * inv255,
        ];
        let a1 = i1[3];
        let a2 = i2[3];

        let res = match op {
            FeCompositeOp::Over => {
                let f = 1.0 - a1;
                [
                    i1[0] + i2[0] * f,
                    i1[1] + i2[1] * f,
                    i1[2] + i2[2] * f,
                    a1 + a2 * f,
                ]
            }
            FeCompositeOp::In => [i1[0] * a2, i1[1] * a2, i1[2] * a2, a1 * a2],
            FeCompositeOp::Out => {
                let f = 1.0 - a2;
                [i1[0] * f, i1[1] * f, i1[2] * f, a1 * f]
            }
            FeCompositeOp::Atop => {
                let f1 = a2;
                let f2 = 1.0 - a1;
                [
                    i1[0] * f1 + i2[0] * f2,
                    i1[1] * f1 + i2[1] * f2,
                    i1[2] * f1 + i2[2] * f2,
                    a1 * f1 + a2 * f2,
                ]
            }
            FeCompositeOp::Xor => {
                let f1 = 1.0 - a2;
                let f2 = 1.0 - a1;
                [
                    i1[0] * f1 + i2[0] * f2,
                    i1[1] * f1 + i2[1] * f2,
                    i1[2] * f1 + i2[2] * f2,
                    a1 * f1 + a2 * f2,
                ]
            }
            FeCompositeOp::Lighter => [
                (i1[0] + i2[0]).min(1.0),
                (i1[1] + i2[1]).min(1.0),
                (i1[2] + i2[2]).min(1.0),
                (a1 + a2).min(1.0),
            ],
            FeCompositeOp::Arithmetic { k1, k2, k3, k4 } => [
                (k1 * i1[0] * i2[0] + k2 * i1[0] + k3 * i2[0] + k4).clamp(0.0, 1.0),
                (k1 * i1[1] * i2[1] + k2 * i1[1] + k3 * i2[1] + k4).clamp(0.0, 1.0),
                (k1 * i1[2] * i2[2] + k2 * i1[2] + k3 * i2[2] + k4).clamp(0.0, 1.0),
                (k1 * a1 * a2 + k2 * a1 + k3 * a2 + k4).clamp(0.0, 1.0),
            ],
        };

        let out_a = clamp_u8_unit(res[3]);
        // Keep premultiplied channels clamped to `[0, out_a]` to guarantee valid unpremultiplication.
        dst[0] = clamp_u8_unit(res[0]).min(out_a);
        dst[1] = clamp_u8_unit(res[1]).min(out_a);
        dst[2] = clamp_u8_unit(res[2]).min(out_a);
        dst[3] = out_a;
    }

    let mut out = RgbaImageBuf {
        width: in1.width,
        height: in1.height,
        data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(orig_mode);
    Ok(out)
}

/// Apply SVG 1.1 `feMerge`: composite `layers` in bottom-to-top painter's order (`Over`).
pub fn fe_merge(layers: &[&RgbaImageBuf]) -> FilterResult<RgbaImageBuf> {
    if layers.is_empty() {
        return Err(FilterError::InvalidParameter(
            "fe_merge requires at least one layer".to_string(),
        ));
    }
    let mut acc = layers[0].to_premultiplied();
    for &layer in &layers[1..] {
        acc = fe_composite(layer, &acc, FeCompositeOp::Over)?;
    }
    acc.convert_alpha_mode_in_place(layers[0].alpha_mode);
    Ok(acc)
}
