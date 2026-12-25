//! Clean-room 2D vector stroker, polygon tessellator, gradient mesh & analytical clipper (Wave 15).
//!
//! 100% pure-Rust & WASM-safe computational geometry & computer graphics engine:
//! - [`curves`]: quadratic/cubic Bezier evaluation, de Casteljau subdivision, exact inflection &
//!   extremum roots, Wang & adaptive flattening, 16-point Gauss-Legendre arc-length quadrature,
//!   Tiller-Hanson parallel offset curves, and Catmull-Rom / Hobby smooth spline fitting
//! - [`stroker`]: analytical 2D path stroker (`Butt`/`Round`/`Square` caps, `Miter`/`Round`/`Bevel`
//!   joins with miter-limit fallback, dash-array + dash-offset splitting, and compound double/triple/
//!   wave/3D border outline expansion)
//! - [`tessellator`]: Eberly hole-bridging ear-clipper, $O(n)$ y-monotone triangulator, and exact
//!   sweep-line scanline tessellator for `FillRule::NonZero` and `FillRule::EvenOdd`
//! - [`gradient_mesh`]: Coons-patch (PDF Type 6), tensor-product patch (PDF Type 7), Gouraud
//!   barycentric triangle rasterizer (EMF/PDF Type 4), and 4-corner bilinear / conical / square
//!   RGBA rasterizers
//! - [`clipper`]: analytical rectangle & Sutherland-Hodgman clippers, general 2D polygon boolean
//!   operations (`Union`/`Intersection`/`Difference`/`Xor`), winding normalizer, and point-in-path
//!   hit-testing

pub mod boolean_pro;
pub mod clipper;
pub mod curves;
pub mod gradient_mesh;
pub mod stroke_pro;
pub mod stroker;
pub mod tessellator;

#[cfg(test)]
mod tests;

pub use clipper::{
    BooleanOp, WindingOrder, boolean_polygon_op, boolean_polygon_op_single, clip_path_to_rect,
    clip_polygon_sutherland_hodgman, clip_rect, contours_signed_area, normalize_contours_winding,
    normalize_winding, point_in_contours, point_in_path, point_in_polygon, polygon_area,
    polygon_signed_area, polygon_winding, winding_number_polygon,
};
pub use curves::{CubicBezier, KAPPA_90, Point2, QuadBezier, fit_catmull_rom, fit_hobby_spline};
pub use gradient_mesh::{
    CoonsPatch, GouraudTriangle, GouraudVertex, RgbaBuffer, TensorPatch, rasterize_bilinear_rect,
    rasterize_conical_gradient, rasterize_gouraud_mesh, rasterize_square_gradient, sample_bilinear,
    sample_conical_gradient, sample_square_gradient,
};
pub use stroker::{
    dash_path, expand_compound_border_colored, expand_compound_border_path, offset_path,
    stroke_compound_path, stroke_to_fill_path, stroke_to_fill_path_with_tolerance,
    wave_transform_path,
};
pub use tessellator::{
    TriangleMesh, bridge_holes, tessellate_contours_sweep, tessellate_path,
    tessellate_polygon_ear_clip, triangulate_y_monotone,
};
