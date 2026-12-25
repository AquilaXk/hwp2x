//! High-accuracy 3D Lookup Table (3D LUT) color transform engine.
//!
//! Implements both:
//! - **Trilinear 3D interpolation** (`LutInterpolation::Trilinear`)
//! - **Sakamoto Tetrahedral 3D interpolation** (`LutInterpolation::Tetrahedral`): partitions each
//!   lattice cell into 6 tetrahedra sharing the main neutral diagonal `(0,0,0) -> (1,1,1)`,
//!   guaranteeing exact neutral-axis preservation even across asymmetric gamut-mapping LUTs.
//!
//! Includes a precomputed Q16 fixed-point path for fast batch transforms over straight `RGBA8`
//! byte buffers and bit-packed premultiplied `u32` scanline buffers from [`crate::renderer::raster_2d`].

use crate::renderer::raster_2d::color_mgmt::icc_parser::{IccError, IccProfile, RenderingIntent};
use crate::renderer::raster_2d::compositor::{
    pack_premul, premultiply_rgba, unpack_premul, unpremultiply_to_rgba,
};
use serde::{Deserialize, Serialize};

/// 3D LUT interpolation strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LutInterpolation {
    /// 8-corner trilinear interpolation.
    Trilinear,
    /// Sakamoto 6-tetrahedron simplex interpolation (preserves exact neutral gray diagonal).
    #[default]
    Tetrahedral,
}

/// Regular `N × N × N` 3D RGB lookup table with dual `f32` and Q16 fixed-point storage.
#[derive(Debug, Clone, PartialEq)]
pub struct Lut3D {
    grid_size: usize,
    /// R-major flattened lattice: index = `(r * n + g) * n + b`.
    table: Vec<[f32; 3]>,
    /// Pre-quantized 16-bit (`0..=65535`) mirror of `table` for integer batch transforms.
    fixed_table: Vec<[u16; 3]>,
    /// Precomputed `(lo_index, q16_fraction)` for every 8-bit input value `0..=255`.
    u8_coords: [(u16, i32); 256],
}

impl Lut3D {
    /// Default recommended LUT resolution (`17 × 17 × 17` = 4,913 lattice nodes).
    pub const DEFAULT_GRID_SIZE: usize = 17;

    /// Construct an identity `N × N × N` 3D LUT (`N >= 2`).
    pub fn identity(grid_size: usize) -> Self {
        Self::from_fn(grid_size, |rgb| rgb)
    }

    /// Construct an `N × N × N` 3D LUT by sampling an analytic color transform `f([r, g, b])`.
    ///
    /// `grid_size` is clamped to `2..=65`.
    pub fn from_fn<F>(grid_size: usize, mut f: F) -> Self
    where
        F: FnMut([f64; 3]) -> [f64; 3],
    {
        let n = grid_size.clamp(2, 65);
        let denom = (n - 1) as f64;
        let total = n * n * n;
        let mut table = Vec::with_capacity(total);
        for ri in 0..n {
            let r = ri as f64 / denom;
            for gi in 0..n {
                let g = gi as f64 / denom;
                for bi in 0..n {
                    let b = bi as f64 / denom;
                    let out = f([r, g, b]);
                    table.push([
                        out[0].clamp(0.0, 1.0) as f32,
                        out[1].clamp(0.0, 1.0) as f32,
                        out[2].clamp(0.0, 1.0) as f32,
                    ]);
                }
            }
        }
        Self::build_from_validated(n, table)
    }

    /// Wrap an existing R-major `table` of length `grid_size^3` (`grid_size >= 2`).
    pub fn from_raw_f32(grid_size: usize, table: Vec<[f32; 3]>) -> Option<Self> {
        if !(2..=65).contains(&grid_size) || table.len() != grid_size * grid_size * grid_size {
            return None;
        }
        Some(Self::build_from_validated(grid_size, table))
    }

    /// Compile an ICC `src -> dst` RGB color transform into a fast `grid_size^3` 3D LUT.
    pub fn from_icc_profiles(
        src: &IccProfile,
        dst: &IccProfile,
        intent: RenderingIntent,
        grid_size: usize,
    ) -> Result<Self, IccError> {
        // Validate transform capability once up front so errors propagate cleanly.
        let _ = IccProfile::convert_rgb(src, dst, [0.5, 0.5, 0.5], intent)?;
        let n = grid_size.clamp(2, 65);
        let denom = (n - 1) as f64;
        let total = n * n * n;
        let mut table = Vec::with_capacity(total);
        for ri in 0..n {
            let r = ri as f64 / denom;
            for gi in 0..n {
                let g = gi as f64 / denom;
                for bi in 0..n {
                    let b = bi as f64 / denom;
                    let out = IccProfile::convert_rgb(src, dst, [r, g, b], intent)?;
                    table.push([
                        out[0].clamp(0.0, 1.0) as f32,
                        out[1].clamp(0.0, 1.0) as f32,
                        out[2].clamp(0.0, 1.0) as f32,
                    ]);
                }
            }
        }
        Ok(Self::build_from_validated(n, table))
    }

    fn build_from_validated(n: usize, table: Vec<[f32; 3]>) -> Self {
        let fixed_table = table
            .iter()
            .map(|&[r, g, b]| {
                [
                    (r.clamp(0.0, 1.0) * 65535.0).round() as u16,
                    (g.clamp(0.0, 1.0) * 65535.0).round() as u16,
                    (b.clamp(0.0, 1.0) * 65535.0).round() as u16,
                ]
            })
            .collect();

        let mut u8_coords = [(0u16, 0i32); 256];
        let max_idx = (n - 2) as u32;
        let intervals = (n - 1) as u32;
        for (val, slot) in u8_coords.iter_mut().enumerate() {
            if val == 0 {
                *slot = (0, 0);
            } else if val == 255 {
                *slot = (max_idx as u16, 65536);
            } else {
                let scaled = ((val as u32) * intervals * 65536 + 127) / 255;
                let idx = (scaled >> 16).min(max_idx);
                let frac = (scaled - (idx << 16)) as i32;
                *slot = (idx as u16, frac);
            }
        }

        Self {
            grid_size: n,
            table,
            fixed_table,
            u8_coords,
        }
    }

    /// Number of lattice points along each axis (`N` for an `N × N × N` LUT).
    #[inline]
    pub const fn grid_size(&self) -> usize {
        self.grid_size
    }

    /// Total number of lattice nodes (`grid_size^3`).
    #[inline]
    pub fn node_count(&self) -> usize {
        self.table.len()
    }

    /// Read-only access to the underlying R-major floating-point lattice.
    #[inline]
    pub fn table(&self) -> &[[f32; 3]] {
        &self.table
    }

    #[inline(always)]
    fn node_index(&self, r: usize, g: usize, b: usize) -> usize {
        (r * self.grid_size + g) * self.grid_size + b
    }

    /// Evaluate the 3D LUT at normalized `[r, g, b]` in `[0.0, 1.0]` using `mode`.
    #[inline]
    pub fn eval(&self, rgb: [f32; 3], mode: LutInterpolation) -> [f32; 3] {
        match mode {
            LutInterpolation::Trilinear => self.eval_trilinear(rgb),
            LutInterpolation::Tetrahedral => self.eval_tetrahedral(rgb),
        }
    }

    /// Evaluate the 3D LUT using standard 8-corner **trilinear** interpolation.
    pub fn eval_trilinear(&self, rgb: [f32; 3]) -> [f32; 3] {
        let n = self.grid_size;
        let max_g = (n - 1) as f32;

        let sr = rgb[0].clamp(0.0, 1.0) * max_g;
        let sg = rgb[1].clamp(0.0, 1.0) * max_g;
        let sb = rgb[2].clamp(0.0, 1.0) * max_g;

        let r0 = (sr.floor() as usize).min(n - 2);
        let g0 = (sg.floor() as usize).min(n - 2);
        let b0 = (sb.floor() as usize).min(n - 2);

        let dr = sr - r0 as f32;
        let dg = sg - g0 as f32;
        let db = sb - b0 as f32;

        let c000 = self.table[self.node_index(r0, g0, b0)];
        let c001 = self.table[self.node_index(r0, g0, b0 + 1)];
        let c010 = self.table[self.node_index(r0, g0 + 1, b0)];
        let c011 = self.table[self.node_index(r0, g0 + 1, b0 + 1)];
        let c100 = self.table[self.node_index(r0 + 1, g0, b0)];
        let c101 = self.table[self.node_index(r0 + 1, g0, b0 + 1)];
        let c110 = self.table[self.node_index(r0 + 1, g0 + 1, b0)];
        let c111 = self.table[self.node_index(r0 + 1, g0 + 1, b0 + 1)];

        let mut out = [0.0f32; 3];
        for ch in 0..3 {
            let c00 = c000[ch] + (c001[ch] - c000[ch]) * db;
            let c01 = c010[ch] + (c011[ch] - c010[ch]) * db;
            let c10 = c100[ch] + (c101[ch] - c100[ch]) * db;
            let c11 = c110[ch] + (c111[ch] - c110[ch]) * db;
            let c0 = c00 + (c01 - c00) * dg;
            let c1 = c10 + (c11 - c10) * dg;
            out[ch] = (c0 + (c1 - c0) * dr).clamp(0.0, 1.0);
        }
        out
    }

    /// Evaluate the 3D LUT using **Sakamoto 6-tetrahedron simplex interpolation**.
    ///
    /// All 6 tetrahedra share the neutral diagonal `(0,0,0) -> (1,1,1)`, so any neutral gray
    /// input `(t, t, t)` depends strictly on `c000` and `c111` with zero chroma contamination
    /// from the 6 off-diagonal cube vertices.
    pub fn eval_tetrahedral(&self, rgb: [f32; 3]) -> [f32; 3] {
        let n = self.grid_size;
        let max_g = (n - 1) as f32;

        let sr = rgb[0].clamp(0.0, 1.0) * max_g;
        let sg = rgb[1].clamp(0.0, 1.0) * max_g;
        let sb = rgb[2].clamp(0.0, 1.0) * max_g;

        let r0 = (sr.floor() as usize).min(n - 2);
        let g0 = (sg.floor() as usize).min(n - 2);
        let b0 = (sb.floor() as usize).min(n - 2);

        let dr = sr - r0 as f32;
        let dg = sg - g0 as f32;
        let db = sb - b0 as f32;

        let c000 = self.table[self.node_index(r0, g0, b0)];
        let c111 = self.table[self.node_index(r0 + 1, g0 + 1, b0 + 1)];

        let mut out = [0.0f32; 3];
        if dr >= dg {
            if dg >= db {
                // Tetrahedron 1: dr >= dg >= db
                let c100 = self.table[self.node_index(r0 + 1, g0, b0)];
                let c110 = self.table[self.node_index(r0 + 1, g0 + 1, b0)];
                for ch in 0..3 {
                    out[ch] = c000[ch]
                        + (c100[ch] - c000[ch]) * dr
                        + (c110[ch] - c100[ch]) * dg
                        + (c111[ch] - c110[ch]) * db;
                }
            } else if dr >= db {
                // Tetrahedron 2: dr >= db > dg
                let c100 = self.table[self.node_index(r0 + 1, g0, b0)];
                let c101 = self.table[self.node_index(r0 + 1, g0, b0 + 1)];
                for ch in 0..3 {
                    out[ch] = c000[ch]
                        + (c100[ch] - c000[ch]) * dr
                        + (c111[ch] - c101[ch]) * dg
                        + (c101[ch] - c100[ch]) * db;
                }
            } else {
                // Tetrahedron 3: db > dr >= dg
                let c001 = self.table[self.node_index(r0, g0, b0 + 1)];
                let c101 = self.table[self.node_index(r0 + 1, g0, b0 + 1)];
                for ch in 0..3 {
                    out[ch] = c000[ch]
                        + (c101[ch] - c001[ch]) * dr
                        + (c111[ch] - c101[ch]) * dg
                        + (c001[ch] - c000[ch]) * db;
                }
            }
        } else if dr >= db {
            // Tetrahedron 4: dg > dr >= db
            let c010 = self.table[self.node_index(r0, g0 + 1, b0)];
            let c110 = self.table[self.node_index(r0 + 1, g0 + 1, b0)];
            for ch in 0..3 {
                out[ch] = c000[ch]
                    + (c110[ch] - c010[ch]) * dr
                    + (c010[ch] - c000[ch]) * dg
                    + (c111[ch] - c110[ch]) * db;
            }
        } else if dg >= db {
            // Tetrahedron 5: dg >= db > dr
            let c010 = self.table[self.node_index(r0, g0 + 1, b0)];
            let c011 = self.table[self.node_index(r0, g0 + 1, b0 + 1)];
            for ch in 0..3 {
                out[ch] = c000[ch]
                    + (c111[ch] - c011[ch]) * dr
                    + (c010[ch] - c000[ch]) * dg
                    + (c011[ch] - c010[ch]) * db;
            }
        } else {
            // Tetrahedron 6: db > dg > dr
            let c001 = self.table[self.node_index(r0, g0, b0 + 1)];
            let c011 = self.table[self.node_index(r0, g0 + 1, b0 + 1)];
            for ch in 0..3 {
                out[ch] = c000[ch]
                    + (c111[ch] - c011[ch]) * dr
                    + (c011[ch] - c001[ch]) * dg
                    + (c001[ch] - c000[ch]) * db;
            }
        }

        [
            out[0].clamp(0.0, 1.0),
            out[1].clamp(0.0, 1.0),
            out[2].clamp(0.0, 1.0),
        ]
    }

    // ── Fast Fixed-Point Q16 Single-Pixel & Batch Transforms ────────────────

    /// Evaluate a single 8-bit RGB triple using zero-float Q16 fixed-point arithmetic.
    #[inline]
    pub fn eval_u8_fixed(&self, r: u8, g: u8, b: u8, mode: LutInterpolation) -> [u8; 3] {
        match mode {
            LutInterpolation::Trilinear => self.eval_u8_trilinear_fixed(r, g, b),
            LutInterpolation::Tetrahedral => self.eval_u8_tetrahedral_fixed(r, g, b),
        }
    }

    #[inline]
    fn eval_u8_trilinear_fixed(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        let (r0_u16, dr) = self.u8_coords[r as usize];
        let (g0_u16, dg) = self.u8_coords[g as usize];
        let (b0_u16, db) = self.u8_coords[b as usize];

        let r0 = r0_u16 as usize;
        let g0 = g0_u16 as usize;
        let b0 = b0_u16 as usize;

        let stride_g = self.grid_size;
        let stride_r = stride_g * stride_g;
        let base = r0 * stride_r + g0 * stride_g + b0;

        let c000 = self.fixed_table[base];
        let c001 = self.fixed_table[base + 1];
        let c010 = self.fixed_table[base + stride_g];
        let c011 = self.fixed_table[base + stride_g + 1];
        let c100 = self.fixed_table[base + stride_r];
        let c101 = self.fixed_table[base + stride_r + 1];
        let c110 = self.fixed_table[base + stride_r + stride_g];
        let c111 = self.fixed_table[base + stride_r + stride_g + 1];

        let dr64 = i64::from(dr);
        let dg64 = i64::from(dg);
        let db64 = i64::from(db);

        let mut out = [0u8; 3];
        for ch in 0..3 {
            let c00 = lerp_q16(i64::from(c000[ch]), i64::from(c001[ch]), db64);
            let c01 = lerp_q16(i64::from(c010[ch]), i64::from(c011[ch]), db64);
            let c10 = lerp_q16(i64::from(c100[ch]), i64::from(c101[ch]), db64);
            let c11 = lerp_q16(i64::from(c110[ch]), i64::from(c111[ch]), db64);
            let c0 = lerp_q16(c00, c01, dg64);
            let c1 = lerp_q16(c10, c11, dg64);
            let val16 = lerp_q16(c0, c1, dr64).clamp(0, 65535);
            out[ch] = ((val16 * 255 + 32767) / 65535) as u8;
        }
        out
    }

    #[inline]
    fn eval_u8_tetrahedral_fixed(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        let (r0_u16, dr) = self.u8_coords[r as usize];
        let (g0_u16, dg) = self.u8_coords[g as usize];
        let (b0_u16, db) = self.u8_coords[b as usize];

        let r0 = r0_u16 as usize;
        let g0 = g0_u16 as usize;
        let b0 = b0_u16 as usize;

        let stride_g = self.grid_size;
        let stride_r = stride_g * stride_g;
        let base = r0 * stride_r + g0 * stride_g + b0;

        let c000 = self.fixed_table[base];
        let c111 = self.fixed_table[base + stride_r + stride_g + 1];

        let dr64 = i64::from(dr);
        let dg64 = i64::from(dg);
        let db64 = i64::from(db);

        let mut out = [0u8; 3];
        if dr >= dg {
            if dg >= db {
                let c100 = self.fixed_table[base + stride_r];
                let c110 = self.fixed_table[base + stride_r + stride_g];
                for ch in 0..3 {
                    let sum = (i64::from(c100[ch]) - i64::from(c000[ch])) * dr64
                        + (i64::from(c110[ch]) - i64::from(c100[ch])) * dg64
                        + (i64::from(c111[ch]) - i64::from(c110[ch])) * db64;
                    let val16 = (i64::from(c000[ch]) + ((sum + 32768) >> 16)).clamp(0, 65535);
                    out[ch] = ((val16 * 255 + 32767) / 65535) as u8;
                }
            } else if dr >= db {
                let c100 = self.fixed_table[base + stride_r];
                let c101 = self.fixed_table[base + stride_r + 1];
                for ch in 0..3 {
                    let sum = (i64::from(c100[ch]) - i64::from(c000[ch])) * dr64
                        + (i64::from(c111[ch]) - i64::from(c101[ch])) * dg64
                        + (i64::from(c101[ch]) - i64::from(c100[ch])) * db64;
                    let val16 = (i64::from(c000[ch]) + ((sum + 32768) >> 16)).clamp(0, 65535);
                    out[ch] = ((val16 * 255 + 32767) / 65535) as u8;
                }
            } else {
                let c001 = self.fixed_table[base + 1];
                let c101 = self.fixed_table[base + stride_r + 1];
                for ch in 0..3 {
                    let sum = (i64::from(c101[ch]) - i64::from(c001[ch])) * dr64
                        + (i64::from(c111[ch]) - i64::from(c101[ch])) * dg64
                        + (i64::from(c001[ch]) - i64::from(c000[ch])) * db64;
                    let val16 = (i64::from(c000[ch]) + ((sum + 32768) >> 16)).clamp(0, 65535);
                    out[ch] = ((val16 * 255 + 32767) / 65535) as u8;
                }
            }
        } else if dr >= db {
            let c010 = self.fixed_table[base + stride_g];
            let c110 = self.fixed_table[base + stride_r + stride_g];
            for ch in 0..3 {
                let sum = (i64::from(c110[ch]) - i64::from(c010[ch])) * dr64
                    + (i64::from(c010[ch]) - i64::from(c000[ch])) * dg64
                    + (i64::from(c111[ch]) - i64::from(c110[ch])) * db64;
                let val16 = (i64::from(c000[ch]) + ((sum + 32768) >> 16)).clamp(0, 65535);
                out[ch] = ((val16 * 255 + 32767) / 65535) as u8;
            }
        } else if dg >= db {
            let c010 = self.fixed_table[base + stride_g];
            let c011 = self.fixed_table[base + stride_g + 1];
            for ch in 0..3 {
                let sum = (i64::from(c111[ch]) - i64::from(c011[ch])) * dr64
                    + (i64::from(c010[ch]) - i64::from(c000[ch])) * dg64
                    + (i64::from(c011[ch]) - i64::from(c010[ch])) * db64;
                let val16 = (i64::from(c000[ch]) + ((sum + 32768) >> 16)).clamp(0, 65535);
                out[ch] = ((val16 * 255 + 32767) / 65535) as u8;
            }
        } else {
            let c001 = self.fixed_table[base + 1];
            let c011 = self.fixed_table[base + stride_g + 1];
            for ch in 0..3 {
                let sum = (i64::from(c111[ch]) - i64::from(c011[ch])) * dr64
                    + (i64::from(c011[ch]) - i64::from(c001[ch])) * dg64
                    + (i64::from(c001[ch]) - i64::from(c000[ch])) * db64;
                let val16 = (i64::from(c000[ch]) + ((sum + 32768) >> 16)).clamp(0, 65535);
                out[ch] = ((val16 * 255 + 32767) / 65535) as u8;
            }
        }
        out
    }

    /// Transform a straight `RGBA8` buffer in-place using the fast fixed-point path, preserving alpha.
    pub fn transform_rgba8_in_place(&self, rgba: &mut [u8], mode: LutInterpolation) {
        for px in rgba.as_chunks_mut::<4>().0 {
            let [r, g, b] = self.eval_u8_fixed(px[0], px[1], px[2], mode);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
    }

    /// Transform a straight `RGBA8` buffer into a newly allocated `RGBA8` buffer, preserving alpha.
    pub fn transform_rgba8(&self, rgba: &[u8], mode: LutInterpolation) -> Vec<u8> {
        let mut out = rgba.to_vec();
        self.transform_rgba8_in_place(&mut out, mode);
        out
    }

    /// Transform a bit-packed premultiplied `u32` buffer (matching `SoftwareRasterizer::pixels_premul_mut()`)
    /// in-place, preserving alpha and premultiplication invariants.
    pub fn transform_premul_u32_in_place(&self, pixels: &mut [u32], mode: LutInterpolation) {
        for p in pixels.iter_mut() {
            let (pr, pg, pb, a) = unpack_premul(*p);
            if a == 0 {
                continue;
            }
            if a == 255 {
                let [r, g, b] = self.eval_u8_fixed(pr, pg, pb, mode);
                *p = pack_premul(r, g, b, 255);
            } else {
                let [sr, sg, sb, sa] = unpremultiply_to_rgba(*p);
                let [r, g, b] = self.eval_u8_fixed(sr, sg, sb, mode);
                *p = premultiply_rgba(r, g, b, sa);
            }
        }
    }
}

#[inline(always)]
fn lerp_q16(a: i64, b: i64, frac: i64) -> i64 {
    a + (((b - a) * frac + 32768) >> 16)
}
