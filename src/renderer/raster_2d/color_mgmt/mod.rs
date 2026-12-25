//! ICC v2/v4 profile parser, tetrahedral 3D LUT color transform, print halftoning, and CMYK prepress engine (Wave 17).
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% WASM-safe.
//!
//! - [`icc_parser`]: Pure-Rust ICC v2/v4 binary parser & serializer (`desc`/`mluc`, `wtpt`,
//!   `rXYZ`/`gXYZ`/`bXYZ`, `curv`, `para` types 0–4, `mft1`/`mft2` LUTs) + built-in sRGB,
//!   Adobe RGB (1998), Display P3, and FOGRA39-approx CMYK profiles.
//! - [`lut_3d`]: High-accuracy 3D LUT engine supporting both Trilinear and Sakamoto 6-tetrahedron
//!   interpolation (exact neutral-axis preservation) + Q16 fixed-point batch RGBA/premul transforms.
//! - [`halftone`]: Ordered Bayer (`2×2`/`4×4`/`8×8`), Clustered-Dot CMYK rotated screens
//!   (`15°`/`75°`/`0°`/`45°`), Error-Diffusion (`FloydSteinberg`, `Atkinson`, `JarvisJudiceNinke`,
//!   `Stucki`, `SierraLite`), and Ulichney Blue-Noise Void-and-Cluster mask generator.
//! - [`prepress`]: Total Area Coverage (`TAC`) ink-limit analysis, heatmap & clamping (`300%`/`280%`),
//!   rich-black vs pure-K (`K=100%`) text enforcement, overprint/knockout simulation, and
//!   4-plate CMYK separation preview buffers.

pub mod halftone;
pub mod icc_parser;
pub mod lut_3d;
pub mod prepress;

#[cfg(test)]
mod tests;

pub use halftone::{
    BAYER_2X2, BAYER_4X4, BAYER_8X8, BayerOrder, BlueNoiseMask, CMYK_ANGLE_BLACK_DEG,
    CMYK_ANGLE_CYAN_DEG, CMYK_ANGLE_MAGENTA_DEG, CMYK_ANGLE_YELLOW_DEG, ClusteredDotConfig,
    CmykHalftonePlates, CmykScreenAngles, ErrorDiffusionKernel, HalftoneMethod, SpotFunction,
    halftone_bayer, halftone_clustered_dot, halftone_cmyk_clustered_dot, halftone_error_diffusion,
    halftone_grayscale, rgba8_to_luma,
};
pub use icc_parser::{
    BRADFORD_D50_TO_D65, BRADFORD_D65_TO_D50, ICC_D50_WHITE, IccColorSpace, IccError, IccHeader,
    IccLut, IccProfile, IccProfileClass, IccXyz, RenderingIntent, ToneCurve,
};
pub use lut_3d::{Lut3D, LutInterpolation};
pub use prepress::{
    BlackClassification, BlackPolicy, CmykSeparationBuffers, OverprintMode, PureKTextConfig,
    SeparationPreviewStyle, TAC_LIMIT_COATED_SHEETFED, TAC_LIMIT_NEWSPRINT, TAC_LIMIT_UNCOATED_WEB,
    TacReport, analyze_tac, build_rich_black, clamp_tac, clamp_tac_buffer, classify_black,
    convert_rich_black_to_pure_k, enforce_pure_k_text, enforce_pure_k_text_buffer,
    enforce_pure_k_text_from_rgb, generate_cmyk_separations, render_tac_heatmap_rgba8,
    simulate_overprint, simulate_overprint_buffer, tac_percent,
};
