//! Pure-Rust ICC v2/v4 binary profile parser, serializer, and built-in color profiles.
//!
//! Supports:
//! - Full 128-byte ICC header parsing & validation (`acsp` signature, version, class, color space,
//!   PCS, rendering intent, D50 illuminant, profile ID)
//! - Tag table parsing for `desc` (v2 ASCII & v4 `mluc` UTF-16BE), `wtpt`, `bkpt`,
//!   `rXYZ`/`gXYZ`/`bXYZ`, `rTRC`/`gTRC`/`bTRC`/`kTRC` (`curv` identity/gamma/sampled &
//!   `para` parametric types 0–4), `chad`, and `A2B0`/`B2A0` (`mft1` 8-bit & `mft2` 16-bit LUTs)
//! - Built-in clean-room profiles: sRGB (IEC 61966-2-1), Adobe RGB (1998), Display P3,
//!   and FOGRA39-approx coated offset CMYK
//! - Exact Bradford chromatic adaptation (D65 ↔ ICC D50 PCS) and cross-profile RGB/CMYK conversion

use crate::model::color::{Cmyk, Xyz};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Exact ICC v2/v4 PCS D50 illuminant encoded as `s15Fixed16Number`
/// (`[0x0000F6D6, 0x00010000, 0x0000D32D] / 65536.0`).
pub const ICC_D50_WHITE: IccXyz = IccXyz {
    x: 0.964_202_9,
    y: 1.0,
    z: 0.824_905_4,
};

/// Bradford chromatic adaptation matrix from CIE D65 to ICC D50 PCS.
pub const BRADFORD_D65_TO_D50: [[f64; 3]; 3] = [
    [1.047_841_4, 0.022_898_8, -0.050_180_2],
    [0.029_555_1, 0.990_490_9, -0.017_066_2],
    [-0.009_245_7, 0.015_062_8, 0.751_844_0],
];

/// Bradford chromatic adaptation matrix from ICC D50 PCS to CIE D65.
pub const BRADFORD_D50_TO_D65: [[f64; 3]; 3] = [
    [0.955_551_3, -0.023_053_0, 0.063_252_9],
    [-0.028_300_3, 1.009_934_7, 0.021_035_8],
    [0.012_317_7, -0.020_517_0, 1.330_419_5],
];

/// Errors encountered when parsing or applying an ICC color profile.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IccError {
    #[error("ICC profile truncated: expected at least {expected} bytes, got {actual}")]
    Truncated { expected: usize, actual: usize },
    #[error("invalid ICC signature at offset 36 (expected 'acsp')")]
    InvalidSignature,
    #[error("declared profile size {declared} exceeds buffer length {actual}")]
    SizeMismatch { declared: usize, actual: usize },
    #[error("tag '{tag}' range [{offset}..{end}] is out of bounds (len {len})")]
    TagOutOfBounds {
        tag: String,
        offset: usize,
        end: usize,
        len: usize,
    },
    #[error("unsupported or malformed tag payload for '{tag}': {detail}")]
    MalformedTag { tag: String, detail: String },
    #[error("profile cannot perform requested transform: {0}")]
    UnsupportedTransform(String),
}

/// CIE XYZ tristimulus in ICC Profile Connection Space (D50, Y normalized to `1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct IccXyz {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl IccXyz {
    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// Adapt from CIE D65 [`Xyz`] (used by `crate::model::color`) to ICC D50 PCS.
    #[inline]
    pub fn from_d65_xyz(xyz: Xyz) -> Self {
        let [x, y, z] = mat3_mul_vec(BRADFORD_D65_TO_D50, [xyz.x, xyz.y, xyz.z]);
        Self { x, y, z }
    }

    /// Adapt from ICC D50 PCS back to CIE D65 [`Xyz`].
    #[inline]
    pub fn to_d65_xyz(self) -> Xyz {
        let [x, y, z] = mat3_mul_vec(BRADFORD_D50_TO_D65, [self.x, self.y, self.z]);
        Xyz { x, y, z }
    }

    #[inline]
    pub const fn to_array(self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }
}

/// ICC Profile/Device class (`header[12..16]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IccProfileClass {
    Input,
    Display,
    Output,
    DeviceLink,
    ColorSpace,
    Abstract,
    NamedColor,
    Unknown([u8; 4]),
}

impl IccProfileClass {
    pub const fn from_sig(sig: [u8; 4]) -> Self {
        match &sig {
            b"scnr" => Self::Input,
            b"mntr" => Self::Display,
            b"prtr" => Self::Output,
            b"link" => Self::DeviceLink,
            b"spac" => Self::ColorSpace,
            b"abst" => Self::Abstract,
            b"nmcl" => Self::NamedColor,
            _ => Self::Unknown(sig),
        }
    }

    pub const fn to_sig(self) -> [u8; 4] {
        match self {
            Self::Input => *b"scnr",
            Self::Display => *b"mntr",
            Self::Output => *b"prtr",
            Self::DeviceLink => *b"link",
            Self::ColorSpace => *b"spac",
            Self::Abstract => *b"abst",
            Self::NamedColor => *b"nmcl",
            Self::Unknown(s) => s,
        }
    }
}

/// ICC Data Color Space or PCS signature (`header[16..20]` / `header[20..24]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IccColorSpace {
    Rgb,
    Cmyk,
    Gray,
    Lab,
    Xyz,
    Other([u8; 4]),
}

impl IccColorSpace {
    pub const fn from_sig(sig: [u8; 4]) -> Self {
        match &sig {
            b"RGB " => Self::Rgb,
            b"CMYK" => Self::Cmyk,
            b"GRAY" => Self::Gray,
            b"Lab " => Self::Lab,
            b"XYZ " => Self::Xyz,
            _ => Self::Other(sig),
        }
    }

    pub const fn to_sig(self) -> [u8; 4] {
        match self {
            Self::Rgb => *b"RGB ",
            Self::Cmyk => *b"CMYK",
            Self::Gray => *b"GRAY",
            Self::Lab => *b"Lab ",
            Self::Xyz => *b"XYZ ",
            Self::Other(s) => s,
        }
    }

    pub const fn channel_count(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb | Self::Lab | Self::Xyz => 3,
            Self::Cmyk => 4,
            Self::Other(_) => 0,
        }
    }
}

/// ICC Rendering Intent (`header[64..68]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RenderingIntent {
    #[default]
    Perceptual = 0,
    RelativeColorimetric = 1,
    Saturation = 2,
    AbsoluteColorimetric = 3,
}

impl RenderingIntent {
    pub const fn from_u32(v: u32) -> Self {
        match v & 0xFFFF {
            0 => Self::Perceptual,
            1 => Self::RelativeColorimetric,
            2 => Self::Saturation,
            3 => Self::AbsoluteColorimetric,
            _ => Self::Perceptual,
        }
    }

    pub const fn to_u32(self) -> u32 {
        self as u32
    }
}

/// Parsed 128-byte ICC profile header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IccHeader {
    pub profile_size: u32,
    pub cmm_type: [u8; 4],
    pub version_major: u8,
    pub version_minor: u8,
    pub version_bugfix: u8,
    pub profile_class: IccProfileClass,
    pub data_color_space: IccColorSpace,
    pub pcs: IccColorSpace,
    pub date_time: [u16; 6],
    pub platform: [u8; 4],
    pub flags: u32,
    pub manufacturer: [u8; 4],
    pub model: [u8; 4],
    pub attributes: u64,
    pub rendering_intent: RenderingIntent,
    pub pcs_illuminant: IccXyz,
    pub creator: [u8; 4],
    pub profile_id: [u8; 16],
}

impl Default for IccHeader {
    fn default() -> Self {
        Self {
            profile_size: 128,
            cmm_type: *b"hwp2",
            version_major: 4,
            version_minor: 3,
            version_bugfix: 0,
            profile_class: IccProfileClass::Display,
            data_color_space: IccColorSpace::Rgb,
            pcs: IccColorSpace::Xyz,
            date_time: [2026, 1, 1, 0, 0, 0],
            platform: *b"APPL",
            flags: 0,
            manufacturer: *b"none",
            model: [0; 4],
            attributes: 0,
            rendering_intent: RenderingIntent::Perceptual,
            pcs_illuminant: ICC_D50_WHITE,
            creator: *b"hwp2",
            profile_id: [0; 16],
        }
    }
}

/// ICC Tone Reproduction Curve (`curv` or `para` types 0–4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToneCurve {
    /// Linear identity transfer (`curv` with count = 0).
    Identity,
    /// Pure power-law gamma (`curv` with count = 1, `u8Fixed8Number`).
    Gamma(f64),
    /// Uniformly sampled 1D LUT (`curv` with count >= 2, normalized `[0.0, 1.0]`).
    Sampled(Vec<f64>),
    /// ICC v4 `parametricCurveType` (`para`) supporting function types 0, 1, 2, 3, and 4.
    ///
    /// Parameters are stored in ICC spec order `[g, a, b, c, d, e, f]` (unused entries zeroed).
    Parametric { func_type: u16, params: [f64; 7] },
}

impl ToneCurve {
    /// IEC 61966-2-1 sRGB transfer curve as ICC v4 `para` type 3 (`g=2.4, a=1/1.055, b=0.055/1.055, c=1/12.92, d=0.04045`).
    pub fn srgb_parametric() -> Self {
        Self::Parametric {
            func_type: 3,
            params: [
                2.4,
                1.0 / 1.055,
                0.055 / 1.055,
                1.0 / 12.92,
                0.04045,
                0.0,
                0.0,
            ],
        }
    }

    /// Evaluate forward TRC (device signal in `[0, 1]` -> linear light in `[0, 1]`).
    pub fn evaluate(&self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Identity => x,
            Self::Gamma(g) => x.powf(*g),
            Self::Sampled(table) => eval_1d_table(table, x),
            Self::Parametric { func_type, params } => {
                let [g, a, b, c, d, e, f] = *params;
                let y = match func_type {
                    0 => x.powf(g),
                    1 => {
                        let threshold = if a.abs() > 1e-12 { -b / a } else { 0.0 };
                        if x >= threshold {
                            (a * x + b).max(0.0).powf(g)
                        } else {
                            0.0
                        }
                    }
                    2 => {
                        let threshold = if a.abs() > 1e-12 { -b / a } else { 0.0 };
                        if x >= threshold {
                            (a * x + b).max(0.0).powf(g) + c
                        } else {
                            c
                        }
                    }
                    3 => {
                        if x >= d {
                            (a * x + b).max(0.0).powf(g)
                        } else {
                            c * x
                        }
                    }
                    4 => {
                        if x >= d {
                            (a * x + b).max(0.0).powf(g) + e
                        } else {
                            c * x + f
                        }
                    }
                    _ => x,
                };
                y.clamp(0.0, 1.0)
            }
        }
    }

    /// Evaluate inverse TRC (linear light in `[0, 1]` -> device signal in `[0, 1]`).
    pub fn evaluate_inverse(&self, y: f64) -> f64 {
        let y = y.clamp(0.0, 1.0);
        match self {
            Self::Identity => y,
            Self::Gamma(g) => {
                if *g <= 1e-12 {
                    y
                } else {
                    y.powf(1.0 / g)
                }
            }
            Self::Sampled(table) => eval_1d_table_inverse(table, y),
            Self::Parametric { func_type, params } => {
                let [g, a, b, c, d, e, f] = *params;
                if g.abs() <= 1e-12 {
                    return y;
                }
                let x = match func_type {
                    0 => y.powf(1.0 / g),
                    1 => {
                        if a.abs() <= 1e-12 {
                            0.0
                        } else {
                            (y.powf(1.0 / g) - b) / a
                        }
                    }
                    2 => {
                        if a.abs() <= 1e-12 || y <= c {
                            0.0
                        } else {
                            ((y - c).max(0.0).powf(1.0 / g) - b) / a
                        }
                    }
                    3 => {
                        let y_split = c * d;
                        if y >= y_split && a.abs() > 1e-12 {
                            (y.powf(1.0 / g) - b) / a
                        } else if c.abs() > 1e-12 {
                            y / c
                        } else {
                            0.0
                        }
                    }
                    4 => {
                        let y_split = c * d + f;
                        if y >= y_split && a.abs() > 1e-12 {
                            ((y - e).max(0.0).powf(1.0 / g) - b) / a
                        } else if c.abs() > 1e-12 {
                            (y - f) / c
                        } else {
                            0.0
                        }
                    }
                    _ => y,
                };
                x.clamp(0.0, 1.0)
            }
        }
    }
}

/// ICC multi-dimensional LUT (`mft1` 8-bit or `mft2` 16-bit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IccLut {
    /// True if encoded as `mft2` (16-bit), false if `mft1` (8-bit).
    pub is_16bit: bool,
    pub in_channels: u8,
    pub out_channels: u8,
    pub grid_points: u8,
    /// 3×3 matrix applied when `in_channels == 3` and input is PCS XYZ.
    pub matrix: [[f64; 3]; 3],
    /// One 1D input table per input channel, values normalized to `[0.0, 1.0]`.
    pub input_tables: Vec<Vec<f64>>,
    /// Flattened CLUT of length `grid_points^(in_channels) * out_channels`, normalized to `[0.0, 1.0]`.
    pub clut: Vec<f64>,
    /// One 1D output table per output channel, values normalized to `[0.0, 1.0]`.
    pub output_tables: Vec<Vec<f64>>,
}

impl IccLut {
    /// Evaluate the full `input_tables -> N-D CLUT multilinear interpolation -> output_tables` pipeline.
    pub fn evaluate(&self, input: &[f64]) -> Vec<f64> {
        let in_ch = self.in_channels as usize;
        let out_ch = self.out_channels as usize;
        let grid = self.grid_points as usize;
        if in_ch == 0 || out_ch == 0 || grid < 2 || input.len() < in_ch {
            return vec![0.0; out_ch];
        }

        // Optional 3×3 matrix when input is 3-channel and matrix is non-identity.
        let mut stage = vec![0.0; in_ch];
        if in_ch == 3 && !is_identity_mat3(self.matrix) {
            let v = mat3_mul_vec(self.matrix, [input[0], input[1], input[2]]);
            stage[0] = v[0].clamp(0.0, 1.0);
            stage[1] = v[1].clamp(0.0, 1.0);
            stage[2] = v[2].clamp(0.0, 1.0);
        } else {
            for (dst, &src) in stage.iter_mut().zip(input.iter()) {
                *dst = src.clamp(0.0, 1.0);
            }
        }

        // 1. Input 1D LUTs.
        for (val, tbl) in stage.iter_mut().zip(self.input_tables.iter()) {
            *val = eval_1d_table(tbl, *val);
        }

        // 2. N-dimensional multilinear CLUT interpolation (supports 1D..=4D, e.g. RGB and CMYK).
        let mut idx_lo = vec![0usize; in_ch];
        let mut frac = vec![0.0f64; in_ch];
        let max_g = (grid - 1) as f64;
        for ((lo_slot, frac_slot), &val) in idx_lo.iter_mut().zip(frac.iter_mut()).zip(stage.iter())
        {
            let pos = val.clamp(0.0, 1.0) * max_g;
            let lo = (pos.floor() as usize).min(grid - 2);
            *lo_slot = lo;
            *frac_slot = (pos - lo as f64).clamp(0.0, 1.0);
        }

        // Strides in ICC CLUT order: first channel varies slowest, last channel varies fastest.
        let mut strides = vec![out_ch; in_ch];
        for i in (0..in_ch.saturating_sub(1)).rev() {
            strides[i] = strides[i + 1] * grid;
        }

        let mut out = vec![0.0f64; out_ch];
        let corners = 1usize << in_ch.min(8);
        for corner in 0..corners {
            let mut weight = 1.0;
            let mut offset = 0usize;
            for dim in 0..in_ch {
                let hi = (corner >> dim) & 1;
                if hi == 1 {
                    weight *= frac[dim];
                    offset += (idx_lo[dim] + 1) * strides[dim];
                } else {
                    weight *= 1.0 - frac[dim];
                    offset += idx_lo[dim] * strides[dim];
                }
            }
            if offset + out_ch <= self.clut.len() {
                for (dst, &clut_val) in out.iter_mut().zip(&self.clut[offset..offset + out_ch]) {
                    *dst += weight * clut_val;
                }
            }
        }

        // 3. Output 1D LUTs.
        for (c, dst) in out.iter_mut().enumerate() {
            if let Some(tbl) = self.output_tables.get(c) {
                *dst = eval_1d_table(tbl, *dst);
            } else {
                *dst = dst.clamp(0.0, 1.0);
            }
        }
        out
    }
}

/// Complete parsed or built-in ICC v2/v4 color profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IccProfile {
    pub header: IccHeader,
    pub description: String,
    pub copyright: Option<String>,
    pub media_white_point: Option<IccXyz>,
    pub media_black_point: Option<IccXyz>,
    pub red_colorant: Option<IccXyz>,
    pub green_colorant: Option<IccXyz>,
    pub blue_colorant: Option<IccXyz>,
    pub red_trc: Option<ToneCurve>,
    pub green_trc: Option<ToneCurve>,
    pub blue_trc: Option<ToneCurve>,
    pub gray_trc: Option<ToneCurve>,
    pub chromatic_adaptation: Option<[[f64; 3]; 3]>,
    pub a2b0: Option<IccLut>,
    pub b2a0: Option<IccLut>,
}

impl IccProfile {
    /// Parse a binary ICC v2 or v4 profile from raw bytes.
    pub fn parse(data: &[u8]) -> Result<Self, IccError> {
        if data.len() < 132 {
            return Err(IccError::Truncated {
                expected: 132,
                actual: data.len(),
            });
        }
        let profile_size = read_u32_be(data, 0) as usize;
        if profile_size < 128 || profile_size > data.len() {
            return Err(IccError::SizeMismatch {
                declared: profile_size,
                actual: data.len(),
            });
        }
        if &data[36..40] != b"acsp" {
            return Err(IccError::InvalidSignature);
        }

        let version_raw = read_u32_be(data, 8);
        let version_major = ((version_raw >> 24) & 0xFF) as u8;
        let version_minor = ((version_raw >> 20) & 0x0F) as u8;
        let version_bugfix = ((version_raw >> 16) & 0x0F) as u8;

        let mut date_time = [0u16; 6];
        for (i, slot) in date_time.iter_mut().enumerate() {
            *slot = read_u16_be(data, 24 + i * 2);
        }

        let mut profile_id = [0u8; 16];
        profile_id.copy_from_slice(&data[84..100]);

        let header = IccHeader {
            profile_size: profile_size as u32,
            cmm_type: read_sig(data, 4),
            version_major,
            version_minor,
            version_bugfix,
            profile_class: IccProfileClass::from_sig(read_sig(data, 12)),
            data_color_space: IccColorSpace::from_sig(read_sig(data, 16)),
            pcs: IccColorSpace::from_sig(read_sig(data, 20)),
            date_time,
            platform: read_sig(data, 40),
            flags: read_u32_be(data, 44),
            manufacturer: read_sig(data, 48),
            model: read_sig(data, 52),
            attributes: read_u64_be(data, 56),
            rendering_intent: RenderingIntent::from_u32(read_u32_be(data, 64)),
            pcs_illuminant: IccXyz {
                x: read_s15fixed16(data, 68),
                y: read_s15fixed16(data, 72),
                z: read_s15fixed16(data, 76),
            },
            creator: read_sig(data, 80),
            profile_id,
        };

        let tag_count = read_u32_be(data, 128) as usize;
        let table_end = 132usize.saturating_add(tag_count.saturating_mul(12));
        if table_end > data.len() {
            return Err(IccError::Truncated {
                expected: table_end,
                actual: data.len(),
            });
        }

        let mut profile = Self {
            header,
            description: String::new(),
            copyright: None,
            media_white_point: None,
            media_black_point: None,
            red_colorant: None,
            green_colorant: None,
            blue_colorant: None,
            red_trc: None,
            green_trc: None,
            blue_trc: None,
            gray_trc: None,
            chromatic_adaptation: None,
            a2b0: None,
            b2a0: None,
        };

        for i in 0..tag_count {
            let entry_off = 132 + i * 12;
            let sig = read_sig(data, entry_off);
            let offset = read_u32_be(data, entry_off + 4) as usize;
            let size = read_u32_be(data, entry_off + 8) as usize;
            let end = offset.saturating_add(size);
            if end > data.len() || offset < 128 {
                return Err(IccError::TagOutOfBounds {
                    tag: sig_to_string(sig),
                    offset,
                    end,
                    len: data.len(),
                });
            }
            let payload = &data[offset..end];
            match &sig {
                b"desc" => profile.description = parse_desc_or_mluc(payload)?,
                b"cprt" => {
                    if let Ok(s) = parse_text_or_mluc(payload) {
                        profile.copyright = Some(s);
                    }
                }
                b"wtpt" => profile.media_white_point = Some(parse_xyz_tag(payload, "wtpt")?),
                b"bkpt" => profile.media_black_point = Some(parse_xyz_tag(payload, "bkpt")?),
                b"rXYZ" => profile.red_colorant = Some(parse_xyz_tag(payload, "rXYZ")?),
                b"gXYZ" => profile.green_colorant = Some(parse_xyz_tag(payload, "gXYZ")?),
                b"bXYZ" => profile.blue_colorant = Some(parse_xyz_tag(payload, "bXYZ")?),
                b"rTRC" => profile.red_trc = Some(parse_trc_tag(payload, "rTRC")?),
                b"gTRC" => profile.green_trc = Some(parse_trc_tag(payload, "gTRC")?),
                b"bTRC" => profile.blue_trc = Some(parse_trc_tag(payload, "bTRC")?),
                b"kTRC" => profile.gray_trc = Some(parse_trc_tag(payload, "kTRC")?),
                b"chad" => {
                    if let Ok(mat) = parse_sf32_mat3(payload) {
                        profile.chromatic_adaptation = Some(mat);
                    }
                }
                b"A2B0" => profile.a2b0 = Some(parse_mft_tag(payload, "A2B0")?),
                b"B2A0" => profile.b2a0 = Some(parse_mft_tag(payload, "B2A0")?),
                _ => {}
            }
        }

        Ok(profile)
    }

    /// Serialize this profile into a standards-compliant ICC binary byte stream.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut tags: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        if !self.description.is_empty() {
            if self.header.version_major >= 4 {
                tags.push((*b"desc", encode_mluc(&self.description)));
            } else {
                tags.push((*b"desc", encode_desc_v2(&self.description)));
            }
        }
        if let Some(cprt) = &self.copyright {
            tags.push((*b"cprt", encode_mluc(cprt)));
        }
        if let Some(wtpt) = self.media_white_point {
            tags.push((*b"wtpt", encode_xyz_tag(wtpt)));
        }
        if let Some(bkpt) = self.media_black_point {
            tags.push((*b"bkpt", encode_xyz_tag(bkpt)));
        }
        if let Some(r) = self.red_colorant {
            tags.push((*b"rXYZ", encode_xyz_tag(r)));
        }
        if let Some(g) = self.green_colorant {
            tags.push((*b"gXYZ", encode_xyz_tag(g)));
        }
        if let Some(b) = self.blue_colorant {
            tags.push((*b"bXYZ", encode_xyz_tag(b)));
        }
        if let Some(trc) = &self.red_trc {
            tags.push((*b"rTRC", encode_trc_tag(trc)));
        }
        if let Some(trc) = &self.green_trc {
            tags.push((*b"gTRC", encode_trc_tag(trc)));
        }
        if let Some(trc) = &self.blue_trc {
            tags.push((*b"bTRC", encode_trc_tag(trc)));
        }
        if let Some(trc) = &self.gray_trc {
            tags.push((*b"kTRC", encode_trc_tag(trc)));
        }
        if let Some(chad) = self.chromatic_adaptation {
            tags.push((*b"chad", encode_sf32_mat3(chad)));
        }
        if let Some(lut) = &self.a2b0 {
            tags.push((*b"A2B0", encode_mft_tag(lut)));
        }
        if let Some(lut) = &self.b2a0 {
            tags.push((*b"B2A0", encode_mft_tag(lut)));
        }

        let header_and_table_len = 128 + 4 + tags.len() * 12;
        let mut cursor = align4(header_and_table_len);
        let mut offsets = Vec::with_capacity(tags.len());
        for (_, payload) in &tags {
            offsets.push((cursor as u32, payload.len() as u32));
            cursor = align4(cursor + payload.len());
        }
        let total_size = cursor;

        let mut out = vec![0u8; total_size];
        write_u32_be(&mut out, 0, total_size as u32);
        out[4..8].copy_from_slice(&self.header.cmm_type);
        let ver = ((self.header.version_major as u32) << 24)
            | (((self.header.version_minor & 0x0F) as u32) << 20)
            | (((self.header.version_bugfix & 0x0F) as u32) << 16);
        write_u32_be(&mut out, 8, ver);
        out[12..16].copy_from_slice(&self.header.profile_class.to_sig());
        out[16..20].copy_from_slice(&self.header.data_color_space.to_sig());
        out[20..24].copy_from_slice(&self.header.pcs.to_sig());
        for (i, &dt) in self.header.date_time.iter().enumerate() {
            write_u16_be(&mut out, 24 + i * 2, dt);
        }
        out[36..40].copy_from_slice(b"acsp");
        out[40..44].copy_from_slice(&self.header.platform);
        write_u32_be(&mut out, 44, self.header.flags);
        out[48..52].copy_from_slice(&self.header.manufacturer);
        out[52..56].copy_from_slice(&self.header.model);
        write_u64_be(&mut out, 56, self.header.attributes);
        write_u32_be(&mut out, 64, self.header.rendering_intent.to_u32());
        write_s15fixed16(&mut out, 68, self.header.pcs_illuminant.x);
        write_s15fixed16(&mut out, 72, self.header.pcs_illuminant.y);
        write_s15fixed16(&mut out, 76, self.header.pcs_illuminant.z);
        out[80..84].copy_from_slice(&self.header.creator);
        out[84..100].copy_from_slice(&self.header.profile_id);

        write_u32_be(&mut out, 128, tags.len() as u32);
        for (i, ((sig, payload), &(off, size))) in tags.iter().zip(offsets.iter()).enumerate() {
            let entry_off = 132 + i * 12;
            out[entry_off..entry_off + 4].copy_from_slice(sig);
            write_u32_be(&mut out, entry_off + 4, off);
            write_u32_be(&mut out, entry_off + 8, size);
            let dst_start = off as usize;
            out[dst_start..dst_start + payload.len()].copy_from_slice(payload);
        }

        out
    }

    // ── Built-in Standard Profiles ──────────────────────────────────────────

    /// Built-in IEC 61966-2-1 sRGB ICC v4 profile (Bradford-adapted to ICC D50 PCS).
    pub fn srgb() -> Self {
        let trc = ToneCurve::srgb_parametric();
        Self {
            header: IccHeader {
                version_major: 4,
                version_minor: 3,
                profile_class: IccProfileClass::Display,
                data_color_space: IccColorSpace::Rgb,
                pcs: IccColorSpace::Xyz,
                rendering_intent: RenderingIntent::Perceptual,
                pcs_illuminant: ICC_D50_WHITE,
                ..IccHeader::default()
            },
            description: "sRGB IEC61966-2.1 (Clean-Room)".to_string(),
            copyright: Some("Apache-2.0 hwp2x built-in profile".to_string()),
            media_white_point: Some(ICC_D50_WHITE),
            media_black_point: Some(IccXyz::new(0.0, 0.0, 0.0)),
            red_colorant: Some(IccXyz::new(0.436_088_7, 0.222_510_8, 0.013_926_1)),
            green_colorant: Some(IccXyz::new(0.385_078_1, 0.716_885_8, 0.097_080_0)),
            blue_colorant: Some(IccXyz::new(0.143_036_1, 0.060_603_4, 0.713_899_4)),
            red_trc: Some(trc.clone()),
            green_trc: Some(trc.clone()),
            blue_trc: Some(trc),
            gray_trc: None,
            chromatic_adaptation: Some(BRADFORD_D65_TO_D50),
            a2b0: None,
            b2a0: None,
        }
    }

    /// Built-in Adobe RGB (1998) ICC v2 profile (`gamma = 563/256 = 2.19921875`, Bradford D50).
    pub fn adobe_rgb_1998() -> Self {
        let gamma = ToneCurve::Gamma(563.0 / 256.0);
        Self {
            header: IccHeader {
                version_major: 2,
                version_minor: 4,
                profile_class: IccProfileClass::Display,
                data_color_space: IccColorSpace::Rgb,
                pcs: IccColorSpace::Xyz,
                rendering_intent: RenderingIntent::RelativeColorimetric,
                pcs_illuminant: ICC_D50_WHITE,
                ..IccHeader::default()
            },
            description: "Adobe RGB (1998) (Clean-Room)".to_string(),
            copyright: Some("Apache-2.0 hwp2x built-in profile".to_string()),
            media_white_point: Some(ICC_D50_WHITE),
            media_black_point: Some(IccXyz::new(0.0, 0.0, 0.0)),
            red_colorant: Some(IccXyz::new(0.609_775_5, 0.311_133_1, 0.019_472_6)),
            green_colorant: Some(IccXyz::new(0.205_249_6, 0.625_661_3, 0.060_879_8)),
            blue_colorant: Some(IccXyz::new(0.149_177_8, 0.063_205_6, 0.744_553_0)),
            red_trc: Some(gamma.clone()),
            green_trc: Some(gamma.clone()),
            blue_trc: Some(gamma),
            gray_trc: None,
            chromatic_adaptation: Some(BRADFORD_D65_TO_D50),
            a2b0: None,
            b2a0: None,
        }
    }

    /// Built-in Display P3 (DCI-P3 primaries, D65 white point, sRGB transfer curve, Bradford D50).
    pub fn display_p3() -> Self {
        let trc = ToneCurve::srgb_parametric();
        Self {
            header: IccHeader {
                version_major: 4,
                version_minor: 3,
                profile_class: IccProfileClass::Display,
                data_color_space: IccColorSpace::Rgb,
                pcs: IccColorSpace::Xyz,
                rendering_intent: RenderingIntent::Perceptual,
                pcs_illuminant: ICC_D50_WHITE,
                ..IccHeader::default()
            },
            description: "Display P3 (Clean-Room)".to_string(),
            copyright: Some("Apache-2.0 hwp2x built-in profile".to_string()),
            media_white_point: Some(ICC_D50_WHITE),
            media_black_point: Some(IccXyz::new(0.0, 0.0, 0.0)),
            red_colorant: Some(IccXyz::new(0.515_157_7, 0.241_208_5, -0.001_049_8)),
            green_colorant: Some(IccXyz::new(0.291_948_8, 0.692_230_9, 0.041_880_7)),
            blue_colorant: Some(IccXyz::new(0.157_096_3, 0.066_560_7, 0.784_074_5)),
            red_trc: Some(trc.clone()),
            green_trc: Some(trc.clone()),
            blue_trc: Some(trc),
            gray_trc: None,
            chromatic_adaptation: Some(BRADFORD_D65_TO_D50),
            a2b0: None,
            b2a0: None,
        }
    }

    /// Built-in FOGRA39-approximate Coated Offset CMYK profile (`prtr`, `CMYK` ↔ `XYZ ` PCS)
    /// containing real serializable `mft2` 16-bit `A2B0` (CMYK→XYZ) and `B2A0` (XYZ→CMYK) LUTs
    /// modeled on ISO 12647-2 coated paper primaries with GCR and 300% ink limiting.
    pub fn fogra39_cmyk() -> Self {
        let a2b0 = build_fogra39_a2b0_lut(5);
        let b2a0 = build_fogra39_b2a0_lut(9);
        Self {
            header: IccHeader {
                version_major: 4,
                version_minor: 3,
                profile_class: IccProfileClass::Output,
                data_color_space: IccColorSpace::Cmyk,
                pcs: IccColorSpace::Xyz,
                rendering_intent: RenderingIntent::RelativeColorimetric,
                pcs_illuminant: ICC_D50_WHITE,
                ..IccHeader::default()
            },
            description: "FOGRA39-Approx Coated Offset CMYK (Clean-Room)".to_string(),
            copyright: Some("Apache-2.0 hwp2x built-in profile".to_string()),
            media_white_point: Some(IccXyz::new(0.850_0, 0.880_0, 0.745_0)),
            media_black_point: Some(IccXyz::new(0.012_0, 0.012_5, 0.010_5)),
            red_colorant: None,
            green_colorant: None,
            blue_colorant: None,
            red_trc: None,
            green_trc: None,
            blue_trc: None,
            gray_trc: None,
            chromatic_adaptation: None,
            a2b0: Some(a2b0),
            b2a0: Some(b2a0),
        }
    }

    // ── Profile Color Transforms ────────────────────────────────────────────

    /// Return the 3×3 matrix mapping linear RGB to PCS D50 XYZ, if colorant tags are present.
    pub fn rgb_to_xyz_matrix(&self) -> Option<[[f64; 3]; 3]> {
        let r = self.red_colorant?;
        let g = self.green_colorant?;
        let b = self.blue_colorant?;
        Some([[r.x, g.x, b.x], [r.y, g.y, b.y], [r.z, g.z, b.z]])
    }

    /// Convert device RGB `[0..=1; 3]` to PCS D50 [`IccXyz`].
    pub fn rgb_to_pcs_xyz(&self, rgb: [f64; 3]) -> Result<IccXyz, IccError> {
        if let (Some(mat), Some(r_trc), Some(g_trc), Some(b_trc)) = (
            self.rgb_to_xyz_matrix(),
            &self.red_trc,
            &self.green_trc,
            &self.blue_trc,
        ) {
            let lin = [
                r_trc.evaluate(rgb[0]),
                g_trc.evaluate(rgb[1]),
                b_trc.evaluate(rgb[2]),
            ];
            let [x, y, z] = mat3_mul_vec(mat, lin);
            return Ok(IccXyz::new(x, y, z));
        }
        if let Some(lut) = &self.a2b0
            && lut.in_channels == 3
            && lut.out_channels == 3
        {
            let out = lut.evaluate(&rgb);
            return Ok(IccXyz::new(
                out[0] * PCS_XYZ_SCALE,
                out[1] * PCS_XYZ_SCALE,
                out[2] * PCS_XYZ_SCALE,
            ));
        }
        Err(IccError::UnsupportedTransform(
            "RGB->PCS requires matrix+TRC tags or 3->3 A2B0 LUT".to_string(),
        ))
    }

    /// Convert PCS D50 [`IccXyz`] to device RGB `[0..=1; 3]`.
    pub fn pcs_xyz_to_rgb(&self, xyz: IccXyz) -> Result<[f64; 3], IccError> {
        if let (Some(mat), Some(r_trc), Some(g_trc), Some(b_trc)) = (
            self.rgb_to_xyz_matrix(),
            &self.red_trc,
            &self.green_trc,
            &self.blue_trc,
        ) {
            let inv = mat3_invert(mat).ok_or_else(|| {
                IccError::UnsupportedTransform("singular RGB->XYZ matrix".to_string())
            })?;
            let lin = mat3_mul_vec(inv, xyz.to_array());
            return Ok([
                r_trc.evaluate_inverse(lin[0]),
                g_trc.evaluate_inverse(lin[1]),
                b_trc.evaluate_inverse(lin[2]),
            ]);
        }
        if let Some(lut) = &self.b2a0
            && lut.in_channels == 3
            && lut.out_channels == 3
        {
            let inp = [
                (xyz.x / PCS_XYZ_SCALE).clamp(0.0, 1.0),
                (xyz.y / PCS_XYZ_SCALE).clamp(0.0, 1.0),
                (xyz.z / PCS_XYZ_SCALE).clamp(0.0, 1.0),
            ];
            let out = lut.evaluate(&inp);
            return Ok([out[0], out[1], out[2]]);
        }
        Err(IccError::UnsupportedTransform(
            "PCS->RGB requires matrix+TRC tags or 3->3 B2A0 LUT".to_string(),
        ))
    }

    /// Convert device CMYK `[0..=1; 4]` to PCS D50 [`IccXyz`] via `A2B0`.
    pub fn cmyk_to_pcs_xyz(&self, cmyk: Cmyk) -> Result<IccXyz, IccError> {
        let lut = self.a2b0.as_ref().ok_or_else(|| {
            IccError::UnsupportedTransform("CMYK->PCS requires A2B0 LUT".to_string())
        })?;
        if lut.in_channels != 4 || lut.out_channels != 3 {
            return Err(IccError::UnsupportedTransform(
                "CMYK A2B0 LUT must have 4 input and 3 output channels".to_string(),
            ));
        }
        let out = lut.evaluate(&[cmyk.c, cmyk.m, cmyk.y, cmyk.k]);
        Ok(IccXyz::new(
            out[0] * PCS_XYZ_SCALE,
            out[1] * PCS_XYZ_SCALE,
            out[2] * PCS_XYZ_SCALE,
        ))
    }

    /// Convert PCS D50 [`IccXyz`] to device [`Cmyk`] via `B2A0`.
    pub fn pcs_xyz_to_cmyk(&self, xyz: IccXyz) -> Result<Cmyk, IccError> {
        let lut = self.b2a0.as_ref().ok_or_else(|| {
            IccError::UnsupportedTransform("PCS->CMYK requires B2A0 LUT".to_string())
        })?;
        if lut.in_channels != 3 || lut.out_channels != 4 {
            return Err(IccError::UnsupportedTransform(
                "CMYK B2A0 LUT must have 3 input and 4 output channels".to_string(),
            ));
        }
        let inp = [
            (xyz.x / PCS_XYZ_SCALE).clamp(0.0, 1.0),
            (xyz.y / PCS_XYZ_SCALE).clamp(0.0, 1.0),
            (xyz.z / PCS_XYZ_SCALE).clamp(0.0, 1.0),
        ];
        let out = lut.evaluate(&inp);
        Ok(Cmyk::new(out[0], out[1], out[2], out[3]))
    }

    /// Convert RGB from `src` profile to `dst` profile through the ICC D50 PCS.
    pub fn convert_rgb(
        src: &Self,
        dst: &Self,
        rgb: [f64; 3],
        intent: RenderingIntent,
    ) -> Result<[f64; 3], IccError> {
        let mut pcs = src.rgb_to_pcs_xyz(rgb)?;
        if intent == RenderingIntent::AbsoluteColorimetric
            && let (Some(src_wp), Some(dst_wp)) = (src.media_white_point, dst.media_white_point)
            && dst_wp.x.abs() > 1e-9
            && dst_wp.y.abs() > 1e-9
            && dst_wp.z.abs() > 1e-9
        {
            pcs = IccXyz::new(
                pcs.x * (src_wp.x / dst_wp.x),
                pcs.y * (src_wp.y / dst_wp.y),
                pcs.z * (src_wp.z / dst_wp.z),
            );
        }
        dst.pcs_xyz_to_rgb(pcs)
    }

    /// Convert RGB in `src` profile to CMYK in `dst_cmyk` output profile.
    pub fn convert_rgb_to_cmyk(
        src: &Self,
        dst_cmyk: &Self,
        rgb: [f64; 3],
    ) -> Result<Cmyk, IccError> {
        let pcs = src.rgb_to_pcs_xyz(rgb)?;
        dst_cmyk.pcs_xyz_to_cmyk(pcs)
    }

    /// Convert CMYK in `src_cmyk` output profile to RGB in `dst_rgb` profile.
    pub fn convert_cmyk_to_rgb(
        src_cmyk: &Self,
        dst_rgb: &Self,
        cmyk: Cmyk,
    ) -> Result<[f64; 3], IccError> {
        let pcs = src_cmyk.cmyk_to_pcs_xyz(cmyk)?;
        dst_rgb.pcs_xyz_to_rgb(pcs)
    }
}

/// ICC v2/v4 PCS XYZ 16-bit encoding full-scale value (`u1Fixed15Number`: `1.0 + 32767/32768`).
const PCS_XYZ_SCALE: f64 = 1.0 + 32767.0 / 32768.0;

// ── Built-in FOGRA39-Approximate Coated CMYK Model ──────────────────────────

/// Evaluate FOGRA39-approximate forward coated-offset subtractive model: CMYK -> PCS D50 XYZ.
///
/// Uses realistic ISO 12647-2 coated substrate reflectance + cyan/magenta/yellow/black ink
/// spectral absorption (modeled in D50 linear RGB and mapped through sRGB D50 matrix) so that
/// pure C/M/Y/K primaries, overprints, and neutral grays reflect coated offset printing behavior.
fn fogra39_analytic_cmyk_to_pcs_xyz(cmyk: [f64; 4]) -> IccXyz {
    let [c, m, y, k] = [
        cmyk[0].clamp(0.0, 1.0),
        cmyk[1].clamp(0.0, 1.0),
        cmyk[2].clamp(0.0, 1.0),
        cmyk[3].clamp(0.0, 1.0),
    ];
    // Apply modest coated-offset dot gain (Murray-Davies / Yule-Nielsen approximation).
    let dot_gain = |v: f64, gain: f64| -> f64 { (v + gain * v * (1.0 - v)).clamp(0.0, 1.0) };
    let ce = dot_gain(c, 0.14);
    let me = dot_gain(m, 0.14);
    let ye = dot_gain(y, 0.12);
    let ke = dot_gain(k, 0.16);

    // Effective RGB transmittance with realistic process-ink unwanted absorptions
    // (cyan absorbs minor green; magenta absorbs minor blue; black has ~3% floor reflectance).
    let r_lin = ((1.0 - 0.94 * ce) * (1.0 - 0.08 * me) * (1.0 - 0.02 * ye) * (1.0 - 0.95 * ke))
        .clamp(0.012, 1.0);
    let g_lin = ((1.0 - 0.22 * ce) * (1.0 - 0.90 * me) * (1.0 - 0.06 * ye) * (1.0 - 0.95 * ke))
        .clamp(0.012, 1.0);
    let b_lin = ((1.0 - 0.05 * ce) * (1.0 - 0.34 * me) * (1.0 - 0.92 * ye) * (1.0 - 0.95 * ke))
        .clamp(0.012, 1.0);

    // Map linear reflectance to ICC D50 PCS XYZ using the Bradford-adapted sRGB D50 matrix.
    let srgb_d50 = [
        [0.436_088_7, 0.385_078_1, 0.143_036_1],
        [0.222_510_8, 0.716_885_8, 0.060_603_4],
        [0.013_926_1, 0.097_080_0, 0.713_899_4],
    ];
    let [x, y_val, z] = mat3_mul_vec(srgb_d50, [r_lin, g_lin, b_lin]);
    IccXyz::new(x, y_val, z)
}

/// Evaluate FOGRA39-approximate inverse separation: PCS D50 XYZ -> CMYK with GCR and 300% TAC cap.
fn fogra39_analytic_pcs_xyz_to_cmyk(xyz: IccXyz) -> [f64; 4] {
    let srgb_d50 = [
        [0.436_088_7, 0.385_078_1, 0.143_036_1],
        [0.222_510_8, 0.716_885_8, 0.060_603_4],
        [0.013_926_1, 0.097_080_0, 0.713_899_4],
    ];
    let inv = mat3_invert(srgb_d50).unwrap_or(IDENTITY_MAT3);
    let lin = mat3_mul_vec(inv, xyz.to_array());
    let srgb_curve = ToneCurve::srgb_parametric();
    let r = srgb_curve.evaluate_inverse(lin[0]);
    let g = srgb_curve.evaluate_inverse(lin[1]);
    let b = srgb_curve.evaluate_inverse(lin[2]);

    // Convert perceptual RGB to CMY then apply smooth GCR black generation.
    let c0 = (1.0 - r).clamp(0.0, 1.0);
    let m0 = (1.0 - g).clamp(0.0, 1.0);
    let y0 = (1.0 - b).clamp(0.0, 1.0);
    let min_cmy = c0.min(m0).min(y0);

    // Medium GCR curve (starts gently in midtones, full black at deep shadows).
    let k = min_cmy.powf(1.25).clamp(0.0, 1.0);
    let denom = (1.0 - k * 0.85).max(1e-6);
    let mut c = ((c0 - k * 0.85) / denom).clamp(0.0, 1.0);
    let mut m = ((m0 - k * 0.85) / denom).clamp(0.0, 1.0);
    let mut y = ((y0 - k * 0.85) / denom).clamp(0.0, 1.0);

    // Enforce FOGRA39 300% TAC limit.
    let tac = c + m + y + k;
    if tac > 3.0 {
        let cmy_budget = (3.0 - k).max(0.0);
        let cmy_sum = c + m + y;
        if cmy_sum > 1e-9 {
            let scale = cmy_budget / cmy_sum;
            c *= scale;
            m *= scale;
            y *= scale;
        }
    }
    [c, m, y, k]
}

fn build_fogra39_a2b0_lut(grid: u8) -> IccLut {
    let g = grid as usize;
    let total = g * g * g * g * 3;
    let mut clut = Vec::with_capacity(total);
    let denom = (g - 1) as f64;
    for ci in 0..g {
        let c = ci as f64 / denom;
        for mi in 0..g {
            let m = mi as f64 / denom;
            for yi in 0..g {
                let y = yi as f64 / denom;
                for ki in 0..g {
                    let k = ki as f64 / denom;
                    let xyz = fogra39_analytic_cmyk_to_pcs_xyz([c, m, y, k]);
                    clut.push((xyz.x / PCS_XYZ_SCALE).clamp(0.0, 1.0));
                    clut.push((xyz.y / PCS_XYZ_SCALE).clamp(0.0, 1.0));
                    clut.push((xyz.z / PCS_XYZ_SCALE).clamp(0.0, 1.0));
                }
            }
        }
    }
    let linear_tbl = |n: usize| -> Vec<f64> { (0..n).map(|i| i as f64 / (n - 1) as f64).collect() };
    IccLut {
        is_16bit: true,
        in_channels: 4,
        out_channels: 3,
        grid_points: grid,
        matrix: IDENTITY_MAT3,
        input_tables: vec![linear_tbl(16); 4],
        clut,
        output_tables: vec![linear_tbl(16); 3],
    }
}

fn build_fogra39_b2a0_lut(grid: u8) -> IccLut {
    let g = grid as usize;
    let total = g * g * g * 4;
    let mut clut = Vec::with_capacity(total);
    let denom = (g - 1) as f64;
    for xi in 0..g {
        let x = (xi as f64 / denom) * PCS_XYZ_SCALE;
        for yi in 0..g {
            let y = (yi as f64 / denom) * PCS_XYZ_SCALE;
            for zi in 0..g {
                let z = (zi as f64 / denom) * PCS_XYZ_SCALE;
                let [c, m, y_ink, k] = fogra39_analytic_pcs_xyz_to_cmyk(IccXyz::new(x, y, z));
                clut.push(c);
                clut.push(m);
                clut.push(y_ink);
                clut.push(k);
            }
        }
    }
    let linear_tbl = |n: usize| -> Vec<f64> { (0..n).map(|i| i as f64 / (n - 1) as f64).collect() };
    IccLut {
        is_16bit: true,
        in_channels: 3,
        out_channels: 4,
        grid_points: grid,
        matrix: IDENTITY_MAT3,
        input_tables: vec![linear_tbl(16); 3],
        clut,
        output_tables: vec![linear_tbl(16); 4],
    }
}

// ── Tag Parsers & Encoders ──────────────────────────────────────────────────

fn parse_xyz_tag(payload: &[u8], tag: &str) -> Result<IccXyz, IccError> {
    if payload.len() < 20 || &payload[0..4] != b"XYZ " {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "expected 'XYZ ' tag of at least 20 bytes".to_string(),
        });
    }
    Ok(IccXyz {
        x: read_s15fixed16(payload, 8),
        y: read_s15fixed16(payload, 12),
        z: read_s15fixed16(payload, 16),
    })
}

fn encode_xyz_tag(xyz: IccXyz) -> Vec<u8> {
    let mut out = vec![0u8; 20];
    out[0..4].copy_from_slice(b"XYZ ");
    write_s15fixed16(&mut out, 8, xyz.x);
    write_s15fixed16(&mut out, 12, xyz.y);
    write_s15fixed16(&mut out, 16, xyz.z);
    out
}

fn parse_desc_or_mluc(payload: &[u8]) -> Result<String, IccError> {
    if payload.len() < 12 {
        return Err(IccError::MalformedTag {
            tag: "desc".to_string(),
            detail: "payload shorter than 12 bytes".to_string(),
        });
    }
    match &payload[0..4] {
        b"desc" => {
            let ascii_len = read_u32_be(payload, 8) as usize;
            let end = 12usize.saturating_add(ascii_len).min(payload.len());
            let raw = &payload[12..end];
            let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
            Ok(String::from_utf8_lossy(trimmed).into_owned())
        }
        b"mluc" => parse_mluc(payload, "desc"),
        b"text" => {
            let raw = &payload[8..];
            let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
            Ok(String::from_utf8_lossy(trimmed).into_owned())
        }
        _ => Err(IccError::MalformedTag {
            tag: "desc".to_string(),
            detail: format!(
                "unexpected description tag type '{}'",
                sig_to_string(read_sig(payload, 0))
            ),
        }),
    }
}

fn parse_text_or_mluc(payload: &[u8]) -> Result<String, IccError> {
    if payload.len() < 8 {
        return Err(IccError::MalformedTag {
            tag: "cprt".to_string(),
            detail: "payload shorter than 8 bytes".to_string(),
        });
    }
    match &payload[0..4] {
        b"mluc" => parse_mluc(payload, "cprt"),
        b"text" => {
            let raw = &payload[8..];
            let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
            Ok(String::from_utf8_lossy(trimmed).into_owned())
        }
        _ => parse_desc_or_mluc(payload),
    }
}

fn parse_mluc(payload: &[u8], tag: &str) -> Result<String, IccError> {
    if payload.len() < 16 {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "mluc header shorter than 16 bytes".to_string(),
        });
    }
    let record_count = read_u32_be(payload, 8) as usize;
    let record_size = read_u32_be(payload, 12) as usize;
    if record_count == 0 || record_size < 12 || payload.len() < 16 + record_size {
        return Ok(String::new());
    }
    let str_len = read_u32_be(payload, 20) as usize;
    let str_off = read_u32_be(payload, 24) as usize;
    let str_end = str_off.saturating_add(str_len);
    if str_end > payload.len() || !str_len.is_multiple_of(2) {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "mluc string slice out of bounds".to_string(),
        });
    }
    let u16s: Vec<u16> = payload[str_off..str_end]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes(*c))
        .collect();
    Ok(String::from_utf16_lossy(&u16s))
}

fn encode_desc_v2(text: &str) -> Vec<u8> {
    let ascii = text.as_bytes();
    let ascii_count = ascii.len() + 1;
    // v2 desc: 4 sig + 4 reserved + 4 ascii_count + ascii + NUL + 8 unicode hdr + 3 scriptcode hdr + 67 script buf
    let mut out = vec![0u8; 12 + ascii_count + 8 + 70];
    out[0..4].copy_from_slice(b"desc");
    write_u32_be(&mut out, 8, ascii_count as u32);
    out[12..12 + ascii.len()].copy_from_slice(ascii);
    out
}

fn encode_mluc(text: &str) -> Vec<u8> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let str_bytes = utf16.len() * 2;
    let str_off = 28usize;
    let mut out = vec![0u8; str_off + str_bytes];
    out[0..4].copy_from_slice(b"mluc");
    write_u32_be(&mut out, 8, 1); // 1 record
    write_u32_be(&mut out, 12, 12); // record size
    out[16..18].copy_from_slice(b"en");
    out[18..20].copy_from_slice(b"US");
    write_u32_be(&mut out, 20, str_bytes as u32);
    write_u32_be(&mut out, 24, str_off as u32);
    for (i, &code) in utf16.iter().enumerate() {
        write_u16_be(&mut out, str_off + i * 2, code);
    }
    out
}

fn parse_trc_tag(payload: &[u8], tag: &str) -> Result<ToneCurve, IccError> {
    if payload.len() < 12 {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "TRC tag shorter than 12 bytes".to_string(),
        });
    }
    match &payload[0..4] {
        b"curv" => {
            let count = read_u32_be(payload, 8) as usize;
            let needed = 12usize.saturating_add(count.saturating_mul(2));
            if needed > payload.len() {
                return Err(IccError::MalformedTag {
                    tag: tag.to_string(),
                    detail: "curv entries truncated".to_string(),
                });
            }
            match count {
                0 => Ok(ToneCurve::Identity),
                1 => {
                    let raw = read_u16_be(payload, 12);
                    Ok(ToneCurve::Gamma(f64::from(raw) / 256.0))
                }
                _ => {
                    let mut entries = Vec::with_capacity(count);
                    for i in 0..count {
                        entries.push(f64::from(read_u16_be(payload, 12 + i * 2)) / 65535.0);
                    }
                    Ok(ToneCurve::Sampled(entries))
                }
            }
        }
        b"para" => {
            let func_type = read_u16_be(payload, 8);
            let param_count = match func_type {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                _ => {
                    return Err(IccError::MalformedTag {
                        tag: tag.to_string(),
                        detail: format!("unsupported para function type {func_type}"),
                    });
                }
            };
            let needed = 12 + param_count * 4;
            if payload.len() < needed {
                return Err(IccError::MalformedTag {
                    tag: tag.to_string(),
                    detail: "para parameters truncated".to_string(),
                });
            }
            let mut params = [0.0f64; 7];
            for (i, slot) in params.iter_mut().take(param_count).enumerate() {
                *slot = read_s15fixed16(payload, 12 + i * 4);
            }
            Ok(ToneCurve::Parametric { func_type, params })
        }
        _ => Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: format!(
                "unexpected TRC type '{}'",
                sig_to_string(read_sig(payload, 0))
            ),
        }),
    }
}

fn encode_trc_tag(trc: &ToneCurve) -> Vec<u8> {
    match trc {
        ToneCurve::Identity => {
            let mut out = vec![0u8; 12];
            out[0..4].copy_from_slice(b"curv");
            write_u32_be(&mut out, 8, 0);
            out
        }
        ToneCurve::Gamma(g) => {
            let mut out = vec![0u8; 14];
            out[0..4].copy_from_slice(b"curv");
            write_u32_be(&mut out, 8, 1);
            let raw = (g.clamp(0.0, 255.996) * 256.0).round() as u16;
            write_u16_be(&mut out, 12, raw);
            out
        }
        ToneCurve::Sampled(entries) => {
            let mut out = vec![0u8; 12 + entries.len() * 2];
            out[0..4].copy_from_slice(b"curv");
            write_u32_be(&mut out, 8, entries.len() as u32);
            for (i, &v) in entries.iter().enumerate() {
                let raw = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
                write_u16_be(&mut out, 12 + i * 2, raw);
            }
            out
        }
        ToneCurve::Parametric { func_type, params } => {
            let count = match func_type {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                _ => 7,
            };
            let mut out = vec![0u8; 12 + count * 4];
            out[0..4].copy_from_slice(b"para");
            write_u16_be(&mut out, 8, *func_type);
            for (i, &p) in params.iter().take(count).enumerate() {
                write_s15fixed16(&mut out, 12 + i * 4, p);
            }
            out
        }
    }
}

fn parse_sf32_mat3(payload: &[u8]) -> Result<[[f64; 3]; 3], IccError> {
    if payload.len() < 44 || &payload[0..4] != b"sf32" {
        return Err(IccError::MalformedTag {
            tag: "chad".to_string(),
            detail: "expected sf32 3x3 matrix (44 bytes)".to_string(),
        });
    }
    let mut m = [[0.0; 3]; 3];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = read_s15fixed16(payload, 8 + (r * 3 + c) * 4);
        }
    }
    Ok(m)
}

fn encode_sf32_mat3(m: [[f64; 3]; 3]) -> Vec<u8> {
    let mut out = vec![0u8; 44];
    out[0..4].copy_from_slice(b"sf32");
    for (r, row) in m.iter().enumerate() {
        for (c, &val) in row.iter().enumerate() {
            write_s15fixed16(&mut out, 8 + (r * 3 + c) * 4, val);
        }
    }
    out
}

fn parse_mft_tag(payload: &[u8], tag: &str) -> Result<IccLut, IccError> {
    if payload.len() < 48 {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "LUT header shorter than 48 bytes".to_string(),
        });
    }
    let is_16bit = match &payload[0..4] {
        b"mft1" => false,
        b"mft2" => true,
        _ => {
            return Err(IccError::MalformedTag {
                tag: tag.to_string(),
                detail: format!(
                    "expected 'mft1' or 'mft2', found '{}'",
                    sig_to_string(read_sig(payload, 0))
                ),
            });
        }
    };

    let in_channels = payload[8];
    let out_channels = payload[9];
    let grid_points = payload[10];
    if in_channels == 0 || in_channels > 8 || out_channels == 0 || grid_points < 2 {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "invalid LUT channel count or grid points".to_string(),
        });
    }

    let mut matrix = [[0.0; 3]; 3];
    for (r, row) in matrix.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = read_s15fixed16(payload, 12 + (r * 3 + c) * 4);
        }
    }

    let (in_entries, out_entries, mut cursor) = if is_16bit {
        if payload.len() < 52 {
            return Err(IccError::MalformedTag {
                tag: tag.to_string(),
                detail: "mft2 header shorter than 52 bytes".to_string(),
            });
        }
        (
            read_u16_be(payload, 48) as usize,
            read_u16_be(payload, 50) as usize,
            52usize,
        )
    } else {
        (256usize, 256usize, 48usize)
    };

    if in_entries < 2 || out_entries < 2 {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "LUT input/output table must have >= 2 entries".to_string(),
        });
    }

    let clut_nodes = (grid_points as usize)
        .checked_pow(u32::from(in_channels))
        .ok_or_else(|| IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "CLUT size overflow".to_string(),
        })?;
    let clut_values = clut_nodes
        .checked_mul(out_channels as usize)
        .ok_or_else(|| IccError::MalformedTag {
            tag: tag.to_string(),
            detail: "CLUT channel overflow".to_string(),
        })?;
    let elem_bytes = if is_16bit { 2usize } else { 1usize };
    let total_elems = (in_channels as usize)
        .saturating_mul(in_entries)
        .saturating_add(clut_values)
        .saturating_add((out_channels as usize).saturating_mul(out_entries));
    let needed = cursor.saturating_add(total_elems.saturating_mul(elem_bytes));
    if needed > payload.len() {
        return Err(IccError::MalformedTag {
            tag: tag.to_string(),
            detail: format!(
                "LUT data truncated: need {needed} bytes, have {}",
                payload.len()
            ),
        });
    }

    let read_val = |buf: &[u8], off: &mut usize| -> f64 {
        if is_16bit {
            let v = f64::from(read_u16_be(buf, *off)) / 65535.0;
            *off += 2;
            v
        } else {
            let v = f64::from(buf[*off]) / 255.0;
            *off += 1;
            v
        }
    };

    let mut input_tables = Vec::with_capacity(in_channels as usize);
    for _ in 0..in_channels {
        let mut tbl = Vec::with_capacity(in_entries);
        for _ in 0..in_entries {
            tbl.push(read_val(payload, &mut cursor));
        }
        input_tables.push(tbl);
    }

    let mut clut = Vec::with_capacity(clut_values);
    for _ in 0..clut_values {
        clut.push(read_val(payload, &mut cursor));
    }

    let mut output_tables = Vec::with_capacity(out_channels as usize);
    for _ in 0..out_channels {
        let mut tbl = Vec::with_capacity(out_entries);
        for _ in 0..out_entries {
            tbl.push(read_val(payload, &mut cursor));
        }
        output_tables.push(tbl);
    }

    Ok(IccLut {
        is_16bit,
        in_channels,
        out_channels,
        grid_points,
        matrix,
        input_tables,
        clut,
        output_tables,
    })
}

fn encode_mft_tag(lut: &IccLut) -> Vec<u8> {
    let header_len = if lut.is_16bit { 52 } else { 48 };
    let in_entries = if lut.is_16bit {
        lut.input_tables.first().map_or(2, Vec::len)
    } else {
        256
    };
    let out_entries = if lut.is_16bit {
        lut.output_tables.first().map_or(2, Vec::len)
    } else {
        256
    };
    let elem_bytes = if lut.is_16bit { 2 } else { 1 };
    let body_elems = lut.in_channels as usize * in_entries
        + lut.clut.len()
        + lut.out_channels as usize * out_entries;
    let mut out = vec![0u8; header_len + body_elems * elem_bytes];

    out[0..4].copy_from_slice(if lut.is_16bit { b"mft2" } else { b"mft1" });
    out[8] = lut.in_channels;
    out[9] = lut.out_channels;
    out[10] = lut.grid_points;

    for (r, row) in lut.matrix.iter().enumerate() {
        for (c, &val) in row.iter().enumerate() {
            write_s15fixed16(&mut out, 12 + (r * 3 + c) * 4, val);
        }
    }
    if lut.is_16bit {
        write_u16_be(&mut out, 48, in_entries as u16);
        write_u16_be(&mut out, 50, out_entries as u16);
    }

    let mut cursor = header_len;
    let write_val = |buf: &mut [u8], off: &mut usize, val: f64| {
        let clamped = val.clamp(0.0, 1.0);
        if lut.is_16bit {
            write_u16_be(buf, *off, (clamped * 65535.0).round() as u16);
            *off += 2;
        } else {
            buf[*off] = (clamped * 255.0).round() as u8;
            *off += 1;
        }
    };

    for i in 0..lut.in_channels as usize {
        if let Some(tbl) = lut.input_tables.get(i) {
            for j in 0..in_entries {
                let t = j as f64 / (in_entries - 1).max(1) as f64;
                let v = if tbl.len() == in_entries {
                    tbl[j]
                } else {
                    eval_1d_table(tbl, t)
                };
                write_val(&mut out, &mut cursor, v);
            }
        } else {
            for j in 0..in_entries {
                write_val(
                    &mut out,
                    &mut cursor,
                    j as f64 / (in_entries - 1).max(1) as f64,
                );
            }
        }
    }
    for &v in &lut.clut {
        write_val(&mut out, &mut cursor, v);
    }
    for i in 0..lut.out_channels as usize {
        if let Some(tbl) = lut.output_tables.get(i) {
            for j in 0..out_entries {
                let t = j as f64 / (out_entries - 1).max(1) as f64;
                let v = if tbl.len() == out_entries {
                    tbl[j]
                } else {
                    eval_1d_table(tbl, t)
                };
                write_val(&mut out, &mut cursor, v);
            }
        } else {
            for j in 0..out_entries {
                write_val(
                    &mut out,
                    &mut cursor,
                    j as f64 / (out_entries - 1).max(1) as f64,
                );
            }
        }
    }

    out
}

// ── Math & Binary Helpers ───────────────────────────────────────────────────

const IDENTITY_MAT3: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

#[inline]
fn is_identity_mat3(m: [[f64; 3]; 3]) -> bool {
    for (r, row) in m.iter().enumerate() {
        for (c, &val) in row.iter().enumerate() {
            let target = if r == c { 1.0 } else { 0.0 };
            if (val - target).abs() > 1e-6 {
                return false;
            }
        }
    }
    true
}

#[inline]
fn mat3_mul_vec(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn mat3_invert(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let [a, b, c] = m[0];
    let [d, e, f] = m[1];
    let [g, h, i] = m[2];
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() <= 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    Some([
        [
            (e * i - f * h) * inv_det,
            (c * h - b * i) * inv_det,
            (b * f - c * e) * inv_det,
        ],
        [
            (f * g - d * i) * inv_det,
            (a * i - c * g) * inv_det,
            (c * d - a * f) * inv_det,
        ],
        [
            (d * h - e * g) * inv_det,
            (b * g - a * h) * inv_det,
            (a * e - b * d) * inv_det,
        ],
    ])
}

fn eval_1d_table(table: &[f64], x: f64) -> f64 {
    if table.is_empty() {
        return x.clamp(0.0, 1.0);
    }
    if table.len() == 1 {
        return table[0].clamp(0.0, 1.0);
    }
    let pos = x.clamp(0.0, 1.0) * (table.len() - 1) as f64;
    let lo = (pos.floor() as usize).min(table.len() - 2);
    let frac = pos - lo as f64;
    (table[lo] + (table[lo + 1] - table[lo]) * frac).clamp(0.0, 1.0)
}

fn eval_1d_table_inverse(table: &[f64], y: f64) -> f64 {
    if table.len() < 2 {
        return y.clamp(0.0, 1.0);
    }
    let y = y.clamp(0.0, 1.0);
    let n = table.len();
    if y <= table[0] {
        return 0.0;
    }
    if y >= table[n - 1] {
        return 1.0;
    }
    // Binary search for monotonic increasing 1D TRC table.
    let mut lo = 0usize;
    let mut hi = n - 1;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if table[mid] <= y {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let y0 = table[lo];
    let y1 = table[hi];
    let t = if (y1 - y0).abs() > 1e-12 {
        (y - y0) / (y1 - y0)
    } else {
        0.0
    };
    ((lo as f64 + t) / (n - 1) as f64).clamp(0.0, 1.0)
}

#[inline]
fn align4(n: usize) -> usize {
    (n + 3) & !3
}

#[inline]
fn read_sig(buf: &[u8], off: usize) -> [u8; 4] {
    [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
}

#[inline]
fn sig_to_string(sig: [u8; 4]) -> String {
    sig.iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

#[inline]
fn read_u16_be(buf: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_be(buf: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u64_be(buf: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[inline]
fn read_s15fixed16(buf: &[u8], off: usize) -> f64 {
    let raw = i32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
    f64::from(raw) / 65536.0
}

#[inline]
fn write_u16_be(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn write_u32_be(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn write_u64_be(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn write_s15fixed16(buf: &mut [u8], off: usize, v: f64) {
    let raw = (v * 65536.0)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    buf[off..off + 4].copy_from_slice(&raw.to_be_bytes());
}
