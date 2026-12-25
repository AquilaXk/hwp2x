//! True 3D chart perspective/orthographic camera engine, 4×4 projection matrices,
//! Painter's Algorithm depth-sorted facet renderer, Lambert directional shading,
//! and 3D Column / Bar / Pie / Surface mesh generators emitting `paint::PaintCommand`s.

use crate::ooxml_chart::axis::{format_general, solve_axis_scale};
use crate::ooxml_chart::layout::estimate_text_width;
use crate::ooxml_chart::theme::ChartTheme;
use crate::ooxml_chart::types::{BarShape3D, ChartFamily, ChartGrouping, ChartModel, View3D};
use crate::paint::{
    BorderLineStyle, FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeStyle, TextDecorations, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;

/// 3D vector / point in right-handed chart space (`+X` right, `+Y` up, `+Z` toward viewer).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }

    pub fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    pub fn cross(self, rhs: Self) -> Self {
        Self::new(
            self.y * rhs.z - self.z * rhs.y,
            self.z * rhs.x - self.x * rhs.z,
            self.x * rhs.y - self.y * rhs.x,
        )
    }

    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    pub fn normalize(self) -> Self {
        let len = self.length();
        if len > 1e-12 && len.is_finite() {
            self.scale(1.0 / len)
        } else {
            Self::new(0.0, 0.0, 1.0)
        }
    }
}

/// Row-major 4×4 homogeneous transformation & projection matrix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4 {
    pub m: [[f64; 4]; 4],
}

impl Mat4 {
    pub const fn identity() -> Self {
        Self {
            m: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Matrix multiplication `self * rhs`.
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, rhs: Self) -> Self {
        let mut out = [[0.0; 4]; 4];
        for (r, out_row) in out.iter_mut().enumerate() {
            for (c, cell) in out_row.iter_mut().enumerate() {
                *cell = self.m[r][0] * rhs.m[0][c]
                    + self.m[r][1] * rhs.m[1][c]
                    + self.m[r][2] * rhs.m[2][c]
                    + self.m[r][3] * rhs.m[3][c];
            }
        }
        Self { m: out }
    }

    pub fn translation(tx: f64, ty: f64, tz: f64) -> Self {
        Self {
            m: [
                [1.0, 0.0, 0.0, tx],
                [0.0, 1.0, 0.0, ty],
                [0.0, 0.0, 1.0, tz],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    pub fn scale(sx: f64, sy: f64, sz: f64) -> Self {
        Self {
            m: [
                [sx, 0.0, 0.0, 0.0],
                [0.0, sy, 0.0, 0.0],
                [0.0, 0.0, sz, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    pub fn rotation_x(angle_rad: f64) -> Self {
        let (s, c) = angle_rad.sin_cos();
        Self {
            m: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, c, -s, 0.0],
                [0.0, s, c, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    pub fn rotation_y(angle_rad: f64) -> Self {
        let (s, c) = angle_rad.sin_cos();
        Self {
            m: [
                [c, 0.0, s, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [-s, 0.0, c, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    pub fn rotation_z(angle_rad: f64) -> Self {
        let (s, c) = angle_rad.sin_cos();
        Self {
            m: [
                [c, -s, 0.0, 0.0],
                [s, c, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Standard right-handed perspective projection matrix (camera looking down `-Z`).
    ///
    /// Maps visible camera-space `z in [-far, -near]` to NDC `z in [-1, 1]` where smaller NDC `z`
    /// is closer to the camera.
    pub fn perspective(fov_y_rad: f64, aspect: f64, near: f64, far: f64) -> Self {
        let f = 1.0 / (fov_y_rad.clamp(0.05, 2.8) * 0.5).tan();
        let a = aspect.max(1e-4);
        let nf = (near - far).min(-1e-6);
        Self {
            m: [
                [f / a, 0.0, 0.0, 0.0],
                [0.0, f, 0.0, 0.0],
                [0.0, 0.0, (far + near) / nf, (2.0 * far * near) / nf],
                [0.0, 0.0, -1.0, 0.0],
            ],
        }
    }

    /// Standard right-handed orthographic projection matrix mapping `[left, right] × [bottom, top]`
    /// and `z in [-far, -near]` to NDC `[-1, 1]^3`.
    pub fn orthographic(left: f64, right: f64, bottom: f64, top: f64, near: f64, far: f64) -> Self {
        let rl = (right - left).max(1e-6);
        let tb = (top - bottom).max(1e-6);
        let fn_span = (far - near).max(1e-6);
        Self {
            m: [
                [2.0 / rl, 0.0, 0.0, -(right + left) / rl],
                [0.0, 2.0 / tb, 0.0, -(top + bottom) / tb],
                [0.0, 0.0, -2.0 / fn_span, -(far + near) / fn_span],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Oblique right-angle-axes cabinet/cavalier shear matrix keeping X and Y orthogonal on screen
    /// while projecting Z along `(shear_x, shear_y)`.
    pub fn oblique_right_angle(shear_x: f64, shear_y: f64) -> Self {
        Self {
            m: [
                [1.0, 0.0, shear_x, 0.0],
                [0.0, 1.0, shear_y, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Multiply matrix by homogeneous point `(p.x, p.y, p.z, 1.0)`, returning `(x, y, z, w)`.
    pub fn transform_vec4(self, p: Vec3) -> [f64; 4] {
        [
            self.m[0][0] * p.x + self.m[0][1] * p.y + self.m[0][2] * p.z + self.m[0][3],
            self.m[1][0] * p.x + self.m[1][1] * p.y + self.m[1][2] * p.z + self.m[1][3],
            self.m[2][0] * p.x + self.m[2][1] * p.y + self.m[2][2] * p.z + self.m[2][3],
            self.m[3][0] * p.x + self.m[3][1] * p.y + self.m[3][2] * p.z + self.m[3][3],
        ]
    }

    /// Multiply matrix by point and perform perspective divide, returning `(ndc, clip_w)`.
    pub fn project_point(self, p: Vec3) -> (Vec3, f64) {
        let [x, y, z, w] = self.transform_vec4(p);
        let inv_w = if w.abs() > 1e-9 { 1.0 / w } else { 1.0 };
        (Vec3::new(x * inv_w, y * inv_w, z * inv_w), w)
    }

    /// Transform a 3D point ignoring perspective divide (for affine view matrices).
    pub fn transform_point_affine(self, p: Vec3) -> Vec3 {
        let [x, y, z, _] = self.transform_vec4(p);
        Vec3::new(x, y, z)
    }
}

/// Screen-space projected vertex with view-space depth for Painter's Algorithm sorting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectedPoint {
    pub x: f64,
    pub y: f64,
    /// Camera-space distance along view axis (larger = farther from camera).
    pub depth: f64,
    pub ndc_z: f64,
    pub clip_w: f64,
}

/// True 3D OOXML-compatible perspective / orthographic camera configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Camera3D {
    /// Elevation / pitch around X axis in degrees (OOXML `<c:rotX>`, typically `-90..=90`).
    pub rot_x_deg: f64,
    /// Azimuth / yaw around Y axis in degrees (OOXML `<c:rotY>`, typically `0..=360`).
    pub rot_y_deg: f64,
    /// Perspective field-of-view intensity in degrees (`0.0` = orthographic, `1..=120` = perspective).
    pub perspective_deg: f64,
    /// Chart depth percentage along Z relative to width (`100.0` = equal depth).
    pub depth_percent: f64,
    /// When `true`, keeps X and Y axes orthogonal on screen (OOXML `<c:rAngAx val="1"/>`).
    pub right_angle_axes: bool,
}

impl Default for Camera3D {
    fn default() -> Self {
        Self {
            rot_x_deg: 20.0,
            rot_y_deg: 25.0,
            perspective_deg: 30.0,
            depth_percent: 100.0,
            right_angle_axes: false,
        }
    }
}

impl From<&View3D> for Camera3D {
    fn from(v: &View3D) -> Self {
        Self {
            rot_x_deg: v.rot_x.clamp(-89.0, 89.0),
            rot_y_deg: v.rot_y,
            perspective_deg: if v.r_ang_ax {
                0.0
            } else {
                v.perspective.clamp(0.0, 120.0)
            },
            depth_percent: v.depth_percent.clamp(20.0, 500.0),
            right_angle_axes: v.r_ang_ax,
        }
    }
}

impl Camera3D {
    /// Construct a perspective camera with given rotation and perspective FOV angle.
    pub fn perspective(rot_x_deg: f64, rot_y_deg: f64, perspective_deg: f64) -> Self {
        Self {
            rot_x_deg,
            rot_y_deg,
            perspective_deg: perspective_deg.clamp(1.0, 120.0),
            depth_percent: 100.0,
            right_angle_axes: false,
        }
    }

    /// Construct a true orthographic camera (no perspective foreshortening).
    pub fn orthographic(rot_x_deg: f64, rot_y_deg: f64) -> Self {
        Self {
            rot_x_deg,
            rot_y_deg,
            perspective_deg: 0.0,
            depth_percent: 100.0,
            right_angle_axes: false,
        }
    }

    /// True if perspective foreshortening is active.
    pub fn is_perspective(&self) -> bool {
        !self.right_angle_axes && self.perspective_deg > 1e-3
    }

    /// Depth scaling factor derived from `depth_percent`.
    pub fn depth_scale(&self) -> f64 {
        (self.depth_percent / 100.0).clamp(0.2, 5.0)
    }

    /// Camera standoff distance along `+Z` (in scene units where scene fits roughly in `[-1, 1]^3`).
    pub fn camera_distance(&self) -> f64 {
        if self.is_perspective() {
            let fov_rad = self.perspective_deg.clamp(5.0, 110.0).to_radians();
            (1.65 / (fov_rad * 0.5).tan()).clamp(2.4, 24.0)
        } else {
            6.0
        }
    }

    /// Build the 4×4 model-view matrix transforming normalized chart space into camera space
    /// (camera sits at origin looking down `-Z`).
    pub fn view_matrix(&self) -> Mat4 {
        let depth_s = self.depth_scale();
        let scale_z = Mat4::scale(1.0, 1.0, depth_s);
        let dist = self.camera_distance();

        if self.right_angle_axes {
            let rx = self.rot_x_deg.clamp(-75.0, 75.0).to_radians();
            let ry = self.rot_y_deg.clamp(-75.0, 75.0).to_radians();
            let shear_x = 0.45 * ry.sin();
            let shear_y = 0.45 * rx.sin();
            let oblique = Mat4::oblique_right_angle(shear_x, shear_y);
            Mat4::translation(0.0, 0.0, -dist).mul(oblique).mul(scale_z)
        } else {
            let rx = Mat4::rotation_x(self.rot_x_deg.clamp(-89.0, 89.0).to_radians());
            let ry = Mat4::rotation_y((-self.rot_y_deg).to_radians());
            Mat4::translation(0.0, 0.0, -dist)
                .mul(rx)
                .mul(ry)
                .mul(scale_z)
        }
    }

    /// Build the 4×4 projection matrix (perspective or orthographic) for the given viewport aspect ratio.
    pub fn projection_matrix(&self, aspect: f64) -> Mat4 {
        let a = aspect.max(0.1);
        if self.is_perspective() {
            let fov_rad = self.perspective_deg.clamp(5.0, 110.0).to_radians();
            let near = 0.25;
            let far = self.camera_distance() + 20.0;
            Mat4::perspective(fov_rad, a, near, far)
        } else {
            let half_h = 1.65;
            let half_w = half_h * a;
            Mat4::orthographic(-half_w, half_w, -half_h, half_h, 0.1, 40.0)
        }
    }

    /// Combined 4×4 view-projection matrix `P * V`.
    pub fn view_projection_matrix(&self, aspect: f64) -> Mat4 {
        self.projection_matrix(aspect).mul(self.view_matrix())
    }

    /// Project a 3D world-space point into 2D screen coordinates within `viewport`.
    pub fn project_point(&self, world_pt: Vec3, viewport: RectPx) -> ProjectedPoint {
        let w = viewport.width.max(1.0);
        let h = viewport.height.max(1.0);
        let aspect = w / h;
        let view = self.view_matrix();
        let proj = self.projection_matrix(aspect);

        let cam_pt = view.transform_point_affine(world_pt);
        let (ndc, clip_w) = proj.project_point(cam_pt);

        let sx = viewport.x + (ndc.x * 0.5 + 0.5) * w;
        let sy = viewport.y + (0.5 - ndc.y * 0.5) * h;

        ProjectedPoint {
            x: sx,
            y: sy,
            // Camera looks down -Z, so `-cam_pt.z` is positive distance in front of the camera.
            depth: -cam_pt.z,
            ndc_z: ndc.z,
            clip_w,
        }
    }
}

/// A planar 3D polygon facet submitted to [`Scene3D`] for Lambert shading and Painter's sorting.
#[derive(Debug, Clone, PartialEq)]
pub struct Face3D {
    /// Counter-clockwise vertices when viewed from the outward normal side.
    pub vertices: Vec<Vec3>,
    pub base_color: PaintColor,
    pub stroke_color: Option<PaintColor>,
    pub stroke_width: f64,
    /// When `false`, back-facing facets (away from camera) are culled.
    pub double_sided: bool,
    /// Optional explicit depth bias (positive pushes slightly farther, negative pulls closer).
    pub depth_bias: f64,
}

impl Face3D {
    pub fn new(vertices: Vec<Vec3>, base_color: PaintColor) -> Self {
        Self {
            vertices,
            base_color,
            stroke_color: None,
            stroke_width: 0.6,
            double_sided: false,
            depth_bias: 0.0,
        }
    }

    pub fn with_stroke(mut self, color: PaintColor, width: f64) -> Self {
        self.stroke_color = Some(color);
        self.stroke_width = width.max(0.0);
        self
    }

    pub fn with_double_sided(mut self, double_sided: bool) -> Self {
        self.double_sided = double_sided;
        self
    }

    pub fn with_depth_bias(mut self, bias: f64) -> Self {
        self.depth_bias = bias;
        self
    }

    /// Outward unit normal computed via Newell's method (robust for quads and arbitrary polygons).
    pub fn normal(&self) -> Vec3 {
        let n = self.vertices.len();
        if n < 3 {
            return Vec3::new(0.0, 0.0, 1.0);
        }
        let mut nx = 0.0;
        let mut ny = 0.0;
        let mut nz = 0.0;
        for i in 0..n {
            let cur = self.vertices[i];
            let next = self.vertices[(i + 1) % n];
            nx += (cur.y - next.y) * (cur.z + next.z);
            ny += (cur.z - next.z) * (cur.x + next.x);
            nz += (cur.x - next.x) * (cur.y + next.y);
        }
        Vec3::new(nx, ny, nz).normalize()
    }

    /// Geometric centroid of this facet in world space.
    pub fn centroid(&self) -> Vec3 {
        if self.vertices.is_empty() {
            return Vec3::ZERO;
        }
        let inv = 1.0 / (self.vertices.len() as f64);
        let mut sum = Vec3::ZERO;
        for &v in &self.vertices {
            sum = sum.add(v);
        }
        sum.scale(inv)
    }
}

/// Depth-sorted projected 2D face produced by [`Scene3D::project_and_sort`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedFace {
    pub screen_points: Vec<(f64, f64)>,
    pub shaded_color: PaintColor,
    pub stroke_color: Option<PaintColor>,
    pub stroke_width: f64,
    /// Average camera-space depth (sorted descending = back-to-front).
    pub avg_depth: f64,
    pub max_depth: f64,
    pub lambert_factor: f64,
    pub face_index: usize,
}

/// Compute Lambert directional diffuse + ambient shaded color for a facet normal.
pub fn shade_lambert(
    base: PaintColor,
    normal: Vec3,
    light_dir: Vec3,
    ambient: f64,
    diffuse: f64,
    double_sided: bool,
) -> (PaintColor, f64) {
    let n = normal.normalize();
    let l = light_dir.normalize();
    let raw_dot = n.dot(l);
    let ndotl = if double_sided {
        raw_dot.abs()
    } else {
        raw_dot.max(0.0)
    };
    let factor = (ambient + diffuse * ndotl).clamp(0.15, 1.35);
    let apply = |c: u8| -> u8 { ((c as f64) * factor).round().clamp(0.0, 255.0) as u8 };
    (
        PaintColor::rgba(apply(base.r), apply(base.g), apply(base.b), base.a),
        factor,
    )
}

/// 3D facet scene supporting Lambert directional lighting and Painter's Algorithm sorting.
#[derive(Debug, Clone)]
pub struct Scene3D {
    pub faces: Vec<Face3D>,
    /// Directional light vector pointing FROM surface TOWARD light source.
    pub light_dir: Vec3,
    pub ambient: f64,
    pub diffuse: f64,
}

impl Default for Scene3D {
    fn default() -> Self {
        Self {
            faces: Vec::new(),
            light_dir: Vec3::new(-0.45, 0.85, 0.65).normalize(),
            ambient: 0.42,
            diffuse: 0.68,
        }
    }
}

impl Scene3D {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_face(&mut self, face: Face3D) {
        if face.vertices.len() >= 3 {
            self.faces.push(face);
        }
    }

    /// Add a closed axis-aligned 3D box `[min, max]` with 6 outward-wound quad faces.
    pub fn add_box(&mut self, min: Vec3, max: Vec3, color: PaintColor, stroke: Option<PaintColor>) {
        let (x0, y0, z0) = (min.x.min(max.x), min.y.min(max.y), min.z.min(max.z));
        let (x1, y1, z1) = (min.x.max(max.x), min.y.max(max.y), min.z.max(max.z));

        let v000 = Vec3::new(x0, y0, z0);
        let v100 = Vec3::new(x1, y0, z0);
        let v110 = Vec3::new(x1, y1, z0);
        let v010 = Vec3::new(x0, y1, z0);

        let v001 = Vec3::new(x0, y0, z1);
        let v101 = Vec3::new(x1, y0, z1);
        let v111 = Vec3::new(x1, y1, z1);
        let v011 = Vec3::new(x0, y1, z1);

        // Counter-clockwise winding viewed from outside the box:
        let quads = [
            vec![v001, v101, v111, v011], // +Z front
            vec![v100, v000, v010, v110], // -Z back
            vec![v101, v100, v110, v111], // +X right
            vec![v000, v001, v011, v010], // -X left
            vec![v011, v111, v110, v010], // +Y top
            vec![v000, v100, v101, v001], // -Y bottom
        ];

        for verts in quads {
            let mut face = Face3D::new(verts, color);
            if let Some(sc) = stroke {
                face = face.with_stroke(sc, 0.55);
            }
            self.push_face(face);
        }
    }

    /// Add an extruded vertical cylinder (for `BarShape3D::Cylinder`) centered at `(cx, cz)`
    /// spanning `y in [y0, y1]`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_vertical_cylinder(
        &mut self,
        cx: f64,
        y0: f64,
        y1: f64,
        cz: f64,
        rx: f64,
        rz: f64,
        segments: usize,
        color: PaintColor,
        stroke: Option<PaintColor>,
    ) {
        let segs = segments.max(6);
        let (lo_y, hi_y) = (y0.min(y1), y0.max(y1));
        let mut top_ring = Vec::with_capacity(segs);
        let mut bot_ring = Vec::with_capacity(segs);

        for i in 0..segs {
            let ang = TAU * (i as f64) / (segs as f64);
            let px = cx + rx * ang.cos();
            let pz = cz + rz * ang.sin();
            top_ring.push(Vec3::new(px, hi_y, pz));
            bot_ring.push(Vec3::new(px, lo_y, pz));
        }

        // Side quads (outward normal points radially outward)
        for i in 0..segs {
            let next = (i + 1) % segs;
            let mut f = Face3D::new(
                vec![bot_ring[next], bot_ring[i], top_ring[i], top_ring[next]],
                color,
            );
            if let Some(sc) = stroke {
                f = f.with_stroke(sc, 0.35);
            }
            self.push_face(f);
        }

        // Top cap (+Y normal => CCW from above = descending angle in XZ when +Z is toward viewer)
        let mut top_cap = top_ring.clone();
        top_cap.reverse();
        let mut top_face = Face3D::new(top_cap, color);
        if let Some(sc) = stroke {
            top_face = top_face.with_stroke(sc, 0.45);
        }
        self.push_face(top_face);

        // Bottom cap (-Y normal)
        let mut bot_face = Face3D::new(bot_ring, color);
        if let Some(sc) = stroke {
            bot_face = bot_face.with_stroke(sc, 0.45);
        }
        self.push_face(bot_face);
    }

    /// Project all facets with `camera`, cull back-facing single-sided facets, compute Lambert
    /// shading, and sort back-to-front via Painter's Algorithm.
    pub fn project_and_sort(&self, camera: &Camera3D, viewport: RectPx) -> Vec<ProjectedFace> {
        let w = viewport.width.max(1.0);
        let h = viewport.height.max(1.0);
        let aspect = w / h;
        let view = camera.view_matrix();
        let proj = camera.projection_matrix(aspect);

        let mut projected = Vec::with_capacity(self.faces.len());

        for (face_index, face) in self.faces.iter().enumerate() {
            if face.vertices.len() < 3 {
                continue;
            }

            let mut screen_points = Vec::with_capacity(face.vertices.len());
            let mut depth_sum = 0.0;
            let mut max_depth = f64::NEG_INFINITY;
            let mut behind_camera = false;

            for &v in &face.vertices {
                let cam_pt = view.transform_point_affine(v);
                let depth = -cam_pt.z;
                if camera.is_perspective() && depth <= 0.05 {
                    behind_camera = true;
                    break;
                }
                let (ndc, _clip_w) = proj.project_point(cam_pt);
                let sx = viewport.x + (ndc.x * 0.5 + 0.5) * w;
                let sy = viewport.y + (0.5 - ndc.y * 0.5) * h;
                if !sx.is_finite() || !sy.is_finite() || !depth.is_finite() {
                    behind_camera = true;
                    break;
                }
                screen_points.push((sx, sy));
                depth_sum += depth;
                max_depth = max_depth.max(depth);
            }

            if behind_camera {
                continue;
            }

            // Compute signed 2D area in screen space (Y-down):
            // A CCW polygon in Y-up NDC becomes clockwise in Y-down screen coordinates,
            // giving a negative shoelace sum for front-facing polygons.
            let signed_area_2x = polygon_signed_area_2x(&screen_points);
            if !face.double_sided && signed_area_2x > 1e-6 {
                continue;
            }

            let normal = face.normal();
            let (shaded_color, lambert_factor) = shade_lambert(
                face.base_color,
                normal,
                self.light_dir,
                self.ambient,
                self.diffuse,
                face.double_sided,
            );

            let avg_depth = depth_sum / (face.vertices.len() as f64) + face.depth_bias;
            projected.push(ProjectedFace {
                screen_points,
                shaded_color,
                stroke_color: face.stroke_color,
                stroke_width: face.stroke_width,
                avg_depth,
                max_depth: max_depth + face.depth_bias,
                lambert_factor,
                face_index,
            });
        }

        // Painter's Algorithm: draw farthest faces first (larger camera distance first).
        projected.sort_by(|a, b| {
            b.avg_depth
                .total_cmp(&a.avg_depth)
                .then_with(|| b.max_depth.total_cmp(&a.max_depth))
                .then_with(|| a.face_index.cmp(&b.face_index))
        });

        projected
    }

    /// Render the depth-sorted 3D scene into `PaintCommand`s.
    pub fn render(&self, camera: &Camera3D, viewport: RectPx) -> Vec<PaintCommand> {
        let sorted = self.project_and_sort(camera, viewport);
        let mut cmds = Vec::with_capacity(sorted.len() * 2);

        for face in sorted {
            let path = VectorPath::from_polygon(&face.screen_points, true);
            cmds.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(face.shaded_color),
            });
            if let Some(sc) = face.stroke_color
                && face.stroke_width > 0.0
            {
                cmds.push(PaintCommand::StrokePath {
                    path,
                    stroke: StrokeStyle {
                        width: face.stroke_width,
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        ..StrokeStyle::solid(face.stroke_width)
                    },
                    color: sc,
                });
            }
        }

        cmds
    }
}

fn polygon_signed_area_2x(pts: &[(f64, f64)]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % n];
        sum += x0 * y1 - x1 * y0;
    }
    sum
}

/// Series input for 3D Column and 3D Bar charts.
#[derive(Debug, Clone, PartialEq)]
pub struct Series3D {
    pub name: String,
    pub values: Vec<f64>,
    pub color: Option<PaintColor>,
}

/// Configuration for 3D Column / Bar charts.
#[derive(Debug, Clone, PartialEq)]
pub struct BarChart3DConfig {
    pub title: Option<String>,
    pub grouping: ChartGrouping,
    pub shape: BarShape3D,
    pub show_walls: bool,
    pub show_gridlines: bool,
    pub show_labels: bool,
}

impl Default for BarChart3DConfig {
    fn default() -> Self {
        Self {
            title: None,
            grouping: ChartGrouping::Clustered,
            shape: BarShape3D::Box,
            show_walls: true,
            show_gridlines: true,
            show_labels: true,
        }
    }
}

/// Slice specification for 3D extruded Pie charts.
#[derive(Debug, Clone, PartialEq)]
pub struct PieSlice3D {
    pub label: String,
    pub value: f64,
    pub color: Option<PaintColor>,
    /// Radial explosion fraction (`0.0` = flush, `0.15` = 15% of radius).
    pub explosion: f64,
}

/// Regular 2D heightfield grid for 3D Surface charts.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceGrid3D {
    pub x_labels: Vec<String>,
    pub z_labels: Vec<String>,
    /// Row-major heights: `heights[z_idx][x_idx]`.
    pub heights: Vec<Vec<f64>>,
    pub title: Option<String>,
}

fn add_chart_walls(scene: &mut Scene3D, x0: f64, x1: f64, y0: f64, y1: f64, z0: f64, z1: f64) {
    let floor_color = PaintColor::rgb(236, 240, 246);
    let back_color = PaintColor::rgb(244, 247, 251);
    let side_color = PaintColor::rgb(229, 235, 243);
    let wall_stroke = PaintColor::rgb(185, 196, 212);

    // Floor (y = y0, normal +Y)
    scene.push_face(
        Face3D::new(
            vec![
                Vec3::new(x0, y0, z1),
                Vec3::new(x1, y0, z1),
                Vec3::new(x1, y0, z0),
                Vec3::new(x0, y0, z0),
            ],
            floor_color,
        )
        .with_stroke(wall_stroke, 0.7)
        .with_double_sided(true)
        .with_depth_bias(0.08),
    );

    // Back wall (z = z0, normal +Z)
    scene.push_face(
        Face3D::new(
            vec![
                Vec3::new(x0, y0, z0),
                Vec3::new(x1, y0, z0),
                Vec3::new(x1, y1, z0),
                Vec3::new(x0, y1, z0),
            ],
            back_color,
        )
        .with_stroke(wall_stroke, 0.7)
        .with_double_sided(true)
        .with_depth_bias(0.08),
    );

    // Left wall (x = x0, normal +X)
    scene.push_face(
        Face3D::new(
            vec![
                Vec3::new(x0, y0, z0),
                Vec3::new(x0, y0, z1),
                Vec3::new(x0, y1, z1),
                Vec3::new(x0, y1, z0),
            ],
            side_color,
        )
        .with_stroke(wall_stroke, 0.7)
        .with_double_sided(true)
        .with_depth_bias(0.08),
    );
}

fn emit_3d_line(
    cmds: &mut Vec<PaintCommand>,
    camera: &Camera3D,
    viewport: RectPx,
    a: Vec3,
    b: Vec3,
    color: PaintColor,
    width: f64,
) {
    let pa = camera.project_point(a, viewport);
    let pb = camera.project_point(b, viewport);
    cmds.push(PaintCommand::StrokeLine {
        x1: pa.x,
        y1: pa.y,
        x2: pb.x,
        y2: pb.y,
        stroke: StrokeStyle::solid(width),
        color,
        border_style: BorderLineStyle::Solid,
    });
}

fn make_text_cmd(
    x: f64,
    y: f64,
    text: String,
    font_size_px: f64,
    bold: bool,
    color: PaintColor,
) -> PaintCommand {
    let width_px = estimate_text_width(&text, font_size_px);
    PaintCommand::DrawText {
        x,
        y,
        text,
        font_family: "Malgun Gothic".to_string(),
        font_resource_id: None,
        font_size_px,
        bold,
        italic: false,
        color,
        width_px,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

/// Render a true 3D Column chart (vertical extruded columns in 3D space with depth rows per series).
pub fn render_3d_column_chart(
    series: &[Series3D],
    categories: &[String],
    camera: &Camera3D,
    viewport: RectPx,
    config: &BarChart3DConfig,
    theme: &ChartTheme,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    if viewport.width <= 1.0 || viewport.height <= 1.0 {
        return cmds;
    }

    // Chart background & border
    cmds.push(PaintCommand::FillRect {
        rect: viewport,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });
    cmds.push(PaintCommand::StrokeRect {
        rect: viewport,
        stroke: StrokeStyle::solid(0.8),
        color: PaintColor::rgb(203, 213, 225),
    });

    let title_pad = if let Some(title) = &config.title {
        let fs = 12.5;
        let tw = estimate_text_width(title, fs);
        let tx = (viewport.x + (viewport.width - tw) * 0.5).max(viewport.x + 6.0);
        cmds.push(make_text_cmd(
            tx,
            viewport.y + 18.0,
            title.clone(),
            fs,
            true,
            PaintColor::rgb(15, 23, 42),
        ));
        24.0
    } else {
        8.0
    };

    let plot_vp = RectPx {
        x: viewport.x + 12.0,
        y: viewport.y + title_pad,
        width: (viewport.width - 24.0).max(20.0),
        height: (viewport.height - title_pad - 12.0).max(20.0),
    };

    let cat_count = categories
        .len()
        .max(series.iter().map(|s| s.values.len()).max().unwrap_or(0));
    if series.is_empty() || cat_count == 0 {
        return cmds;
    }

    // Compute value range
    let mut data_min = 0.0_f64;
    let mut data_max = 0.0_f64;
    match config.grouping {
        ChartGrouping::Clustered => {
            for s in series {
                for &v in &s.values {
                    if v.is_finite() {
                        data_min = data_min.min(v);
                        data_max = data_max.max(v);
                    }
                }
            }
        }
        ChartGrouping::Stacked | ChartGrouping::PercentStacked => {
            for ci in 0..cat_count {
                let mut pos = 0.0;
                let mut neg = 0.0;
                for s in series {
                    let v = s.values.get(ci).copied().unwrap_or(0.0);
                    if v.is_finite() {
                        if v >= 0.0 {
                            pos += v;
                        } else {
                            neg += v;
                        }
                    }
                }
                data_max = data_max.max(pos);
                data_min = data_min.min(neg);
            }
        }
    }

    let is_pct = config.grouping == ChartGrouping::PercentStacked;
    let scale = solve_axis_scale(data_min, data_max, None, true, is_pct, true);

    let x_min = -1.0;
    let x_max = 1.0;
    let y_min = -0.85;
    let y_max = 0.85;
    let z_min = -0.75;
    let z_max = 0.75;

    let map_y = |v: f64| -> f64 {
        let t = scale.value_to_norm_clamped(v).unwrap_or(0.0);
        y_min + t * (y_max - y_min)
    };
    let y_zero = map_y(0.0);

    let mut scene = Scene3D::new();
    if config.show_walls {
        add_chart_walls(&mut scene, x_min, x_max, y_min, y_max, z_min, z_max);
    }

    let cat_step = (x_max - x_min) / (cat_count as f64);
    let ser_count = series.len();
    let depth_rows = if config.grouping == ChartGrouping::Clustered {
        ser_count
    } else {
        1
    };
    let z_step = (z_max - z_min) / (depth_rows as f64);

    let mut pos_stack = vec![0.0_f64; cat_count];
    let mut neg_stack = vec![0.0_f64; cat_count];

    for (si, ser) in series.iter().enumerate() {
        let base_col = ser
            .color
            .unwrap_or_else(|| PaintColor::from(theme.series_color(si)));
        let stroke_col = base_col.darken(0.28);

        let z_row = if config.grouping == ChartGrouping::Clustered {
            // Series 0 in front (+Z), later series toward back (-Z)
            let row_idx = ser_count - 1 - si;
            (
                z_min + (row_idx as f64 + 0.16) * z_step,
                z_min + (row_idx as f64 + 0.84) * z_step,
            )
        } else {
            (
                z_min + 0.22 * (z_max - z_min),
                z_max - 0.22 * (z_max - z_min),
            )
        };

        for ci in 0..cat_count {
            let raw = ser.values.get(ci).copied().unwrap_or(0.0);
            if !raw.is_finite() {
                continue;
            }
            let (v0, v1) = match config.grouping {
                ChartGrouping::Clustered => (0.0, raw),
                ChartGrouping::Stacked => {
                    if raw >= 0.0 {
                        let lo = pos_stack[ci];
                        pos_stack[ci] += raw;
                        (lo, pos_stack[ci])
                    } else {
                        let hi = neg_stack[ci];
                        neg_stack[ci] += raw;
                        (neg_stack[ci], hi)
                    }
                }
                ChartGrouping::PercentStacked => {
                    let total: f64 = series
                        .iter()
                        .map(|s| s.values.get(ci).copied().unwrap_or(0.0).abs())
                        .sum();
                    let pct = if total > 1e-12 {
                        (raw / total) * 100.0
                    } else {
                        0.0
                    };
                    if pct >= 0.0 {
                        let lo = pos_stack[ci];
                        pos_stack[ci] += pct;
                        (lo, pos_stack[ci])
                    } else {
                        let hi = neg_stack[ci];
                        neg_stack[ci] += pct;
                        (neg_stack[ci], hi)
                    }
                }
            };

            let y0 = map_y(v0);
            let y1 = map_y(v1);
            if (y1 - y0).abs() < 1e-5 {
                continue;
            }
            let bx0 = x_min + (ci as f64 + 0.18) * cat_step;
            let bx1 = x_min + (ci as f64 + 0.82) * cat_step;

            match config.shape {
                BarShape3D::Cylinder => {
                    scene.add_vertical_cylinder(
                        0.5 * (bx0 + bx1),
                        y0,
                        y1,
                        0.5 * (z_row.0 + z_row.1),
                        0.5 * (bx1 - bx0),
                        0.5 * (z_row.1 - z_row.0),
                        16,
                        base_col,
                        Some(stroke_col),
                    );
                }
                _ => {
                    scene.add_box(
                        Vec3::new(bx0, y0.min(y1), z_row.0),
                        Vec3::new(bx1, y0.max(y1), z_row.1),
                        base_col,
                        Some(stroke_col),
                    );
                }
            }
        }
    }

    // Emit back-wall gridlines before 3D bars
    if config.show_gridlines {
        let grid_col = PaintColor::rgb(203, 213, 225);
        for &tick in &scale.ticks {
            let ty = map_y(tick);
            emit_3d_line(
                &mut cmds,
                camera,
                plot_vp,
                Vec3::new(x_min, ty, z_min),
                Vec3::new(x_max, ty, z_min),
                grid_col,
                0.6,
            );
            emit_3d_line(
                &mut cmds,
                camera,
                plot_vp,
                Vec3::new(x_min, ty, z_min),
                Vec3::new(x_min, ty, z_max),
                grid_col,
                0.6,
            );
        }
    }

    // Depth-sorted 3D faces
    cmds.extend(scene.render(camera, plot_vp));

    // Zero baseline highlight on front edge
    if data_min < 0.0 && data_max > 0.0 {
        emit_3d_line(
            &mut cmds,
            camera,
            plot_vp,
            Vec3::new(x_min, y_zero, z_max),
            Vec3::new(x_max, y_zero, z_max),
            PaintColor::rgb(71, 85, 105),
            0.9,
        );
    }

    // Category & value axis labels
    if config.show_labels {
        let label_col = PaintColor::rgb(51, 65, 85);
        for (ci, cat) in categories.iter().take(cat_count).enumerate() {
            let cx = x_min + (ci as f64 + 0.5) * cat_step;
            let p = camera.project_point(Vec3::new(cx, y_min - 0.10, z_max + 0.08), plot_vp);
            let tw = estimate_text_width(cat, 8.5);
            cmds.push(make_text_cmd(
                p.x - tw * 0.5,
                p.y + 4.0,
                cat.clone(),
                8.5,
                false,
                label_col,
            ));
        }
        for &tick in &scale.ticks {
            let ty = map_y(tick);
            let p = camera.project_point(Vec3::new(x_min - 0.14, ty, z_max), plot_vp);
            let txt = if is_pct {
                format!("{}%", format_general(tick))
            } else {
                format_general(tick)
            };
            let tw = estimate_text_width(&txt, 8.0);
            cmds.push(make_text_cmd(
                (p.x - tw).max(viewport.x + 2.0),
                p.y + 3.0,
                txt,
                8.0,
                false,
                label_col,
            ));
        }
    }

    cmds
}

/// Render a true 3D Horizontal Bar chart (bars extruded along `+X`, categories along `Y`).
pub fn render_3d_bar_chart(
    series: &[Series3D],
    categories: &[String],
    camera: &Camera3D,
    viewport: RectPx,
    config: &BarChart3DConfig,
    theme: &ChartTheme,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    if viewport.width <= 1.0 || viewport.height <= 1.0 {
        return cmds;
    }

    cmds.push(PaintCommand::FillRect {
        rect: viewport,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });
    cmds.push(PaintCommand::StrokeRect {
        rect: viewport,
        stroke: StrokeStyle::solid(0.8),
        color: PaintColor::rgb(203, 213, 225),
    });

    let title_pad = if let Some(title) = &config.title {
        let fs = 12.5;
        let tw = estimate_text_width(title, fs);
        let tx = (viewport.x + (viewport.width - tw) * 0.5).max(viewport.x + 6.0);
        cmds.push(make_text_cmd(
            tx,
            viewport.y + 18.0,
            title.clone(),
            fs,
            true,
            PaintColor::rgb(15, 23, 42),
        ));
        24.0
    } else {
        8.0
    };

    let plot_vp = RectPx {
        x: viewport.x + 12.0,
        y: viewport.y + title_pad,
        width: (viewport.width - 24.0).max(20.0),
        height: (viewport.height - title_pad - 12.0).max(20.0),
    };

    let cat_count = categories
        .len()
        .max(series.iter().map(|s| s.values.len()).max().unwrap_or(0));
    if series.is_empty() || cat_count == 0 {
        return cmds;
    }

    let mut data_min = 0.0_f64;
    let mut data_max = 0.0_f64;
    for s in series {
        for &v in &s.values {
            if v.is_finite() {
                data_min = data_min.min(v);
                data_max = data_max.max(v);
            }
        }
    }
    let scale = solve_axis_scale(data_min, data_max, None, true, false, true);

    let x_min = -1.0;
    let x_max = 1.0;
    let y_min = -0.85;
    let y_max = 0.85;
    let z_min = -0.65;
    let z_max = 0.65;

    let map_x = |v: f64| -> f64 {
        let t = scale.value_to_norm_clamped(v).unwrap_or(0.0);
        x_min + t * (x_max - x_min)
    };

    let mut scene = Scene3D::new();
    if config.show_walls {
        add_chart_walls(&mut scene, x_min, x_max, y_min, y_max, z_min, z_max);
    }

    let cat_step = (y_max - y_min) / (cat_count as f64);
    let ser_count = series.len();
    let z_step = (z_max - z_min) / (ser_count as f64);

    for (si, ser) in series.iter().enumerate() {
        let base_col = ser
            .color
            .unwrap_or_else(|| PaintColor::from(theme.series_color(si)));
        let stroke_col = base_col.darken(0.28);
        let row_idx = ser_count - 1 - si;
        let bz0 = z_min + (row_idx as f64 + 0.18) * z_step;
        let bz1 = z_min + (row_idx as f64 + 0.82) * z_step;

        for ci in 0..cat_count {
            let v = ser.values.get(ci).copied().unwrap_or(0.0);
            if !v.is_finite() {
                continue;
            }
            let x0 = map_x(0.0);
            let x1 = map_x(v);
            if (x1 - x0).abs() < 1e-5 {
                continue;
            }
            // Top category at +Y, last category at -Y
            let inv_ci = cat_count - 1 - ci;
            let by0 = y_min + (inv_ci as f64 + 0.18) * cat_step;
            let by1 = y_min + (inv_ci as f64 + 0.82) * cat_step;
            scene.add_box(
                Vec3::new(x0.min(x1), by0, bz0),
                Vec3::new(x0.max(x1), by1, bz1),
                base_col,
                Some(stroke_col),
            );
        }
    }

    if config.show_gridlines {
        let grid_col = PaintColor::rgb(203, 213, 225);
        for &tick in &scale.ticks {
            let tx = map_x(tick);
            emit_3d_line(
                &mut cmds,
                camera,
                plot_vp,
                Vec3::new(tx, y_min, z_min),
                Vec3::new(tx, y_max, z_min),
                grid_col,
                0.6,
            );
            emit_3d_line(
                &mut cmds,
                camera,
                plot_vp,
                Vec3::new(tx, y_min, z_min),
                Vec3::new(tx, y_min, z_max),
                grid_col,
                0.6,
            );
        }
    }

    cmds.extend(scene.render(camera, plot_vp));

    if config.show_labels {
        let label_col = PaintColor::rgb(51, 65, 85);
        for (ci, cat) in categories.iter().take(cat_count).enumerate() {
            let inv_ci = cat_count - 1 - ci;
            let cy = y_min + (inv_ci as f64 + 0.5) * cat_step;
            let p = camera.project_point(Vec3::new(x_min - 0.14, cy, z_max), plot_vp);
            let tw = estimate_text_width(cat, 8.5);
            cmds.push(make_text_cmd(
                (p.x - tw).max(viewport.x + 2.0),
                p.y + 3.0,
                cat.clone(),
                8.5,
                false,
                label_col,
            ));
        }
    }

    cmds
}

/// Render a true 3D extruded Pie chart with per-slice explosion, top/bottom caps,
/// outer cylindrical rim facets, and inner radial cut walls sorted via Painter's Algorithm.
pub fn render_3d_pie_chart(
    slices: &[PieSlice3D],
    camera: &Camera3D,
    viewport: RectPx,
    thickness: f64,
    segments_per_circle: usize,
    theme: &ChartTheme,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    if viewport.width <= 1.0 || viewport.height <= 1.0 || slices.is_empty() {
        return cmds;
    }

    cmds.push(PaintCommand::FillRect {
        rect: viewport,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });
    cmds.push(PaintCommand::StrokeRect {
        rect: viewport,
        stroke: StrokeStyle::solid(0.8),
        color: PaintColor::rgb(203, 213, 225),
    });

    let total: f64 = slices
        .iter()
        .map(|s| {
            if s.value.is_finite() {
                s.value.max(0.0)
            } else {
                0.0
            }
        })
        .sum();
    if total <= 1e-12 {
        return cmds;
    }

    let radius = 0.92;
    let half_h = thickness.clamp(0.06, 0.8) * 0.5;
    let circle_segs = segments_per_circle.clamp(24, 180);

    let mut scene = Scene3D::new();
    let mut cur_angle = -std::f64::consts::FRAC_PI_2;
    let mut label_anchors: Vec<(Vec3, String)> = Vec::new();

    for (idx, slice) in slices.iter().enumerate() {
        let val = if slice.value.is_finite() {
            slice.value.max(0.0)
        } else {
            0.0
        };
        if val <= 1e-12 {
            continue;
        }
        let sweep = TAU * (val / total);
        let start_a = cur_angle;
        let end_a = cur_angle + sweep;
        let mid_a = 0.5 * (start_a + end_a);
        cur_angle = end_a;

        let explode = slice.explosion.clamp(0.0, 0.5) * radius;
        let ox = explode * mid_a.cos();
        let oz = explode * mid_a.sin();

        let base_col = slice
            .color
            .unwrap_or_else(|| PaintColor::from(theme.series_color(idx)));
        let stroke_col = base_col.darken(0.25);

        let steps = ((sweep / TAU) * (circle_segs as f64)).ceil().max(2.0) as usize;
        let center_top = Vec3::new(ox, half_h, oz);
        let center_bot = Vec3::new(ox, -half_h, oz);

        let mut arc_top = Vec::with_capacity(steps + 1);
        let mut arc_bot = Vec::with_capacity(steps + 1);
        for s in 0..=steps {
            let a = start_a + sweep * (s as f64) / (steps as f64);
            let px = ox + radius * a.cos();
            let pz = oz + radius * a.sin();
            arc_top.push(Vec3::new(px, half_h, pz));
            arc_bot.push(Vec3::new(px, -half_h, pz));
        }

        // Top & bottom wedge triangular fan facets (individual triangles sort cleanly with exploded rims)
        for s in 0..steps {
            // Top triangle: outward normal +Y => CCW from above: center -> arc[s+1] -> arc[s]
            scene.push_face(
                Face3D::new(vec![center_top, arc_top[s + 1], arc_top[s]], base_col)
                    .with_stroke(base_col, 0.3),
            );
            // Bottom triangle: outward normal -Y
            scene.push_face(
                Face3D::new(vec![center_bot, arc_bot[s], arc_bot[s + 1]], base_col)
                    .with_stroke(stroke_col, 0.3),
            );
            // Outer cylindrical rim quad: outward radial normal
            scene.push_face(
                Face3D::new(
                    vec![arc_bot[s + 1], arc_bot[s], arc_top[s], arc_top[s + 1]],
                    base_col,
                )
                .with_stroke(stroke_col, 0.35),
            );
        }

        // Radial start & end cut walls (visible when exploded or partial)
        scene.push_face(
            Face3D::new(
                vec![center_bot, arc_bot[0], arc_top[0], center_top],
                base_col,
            )
            .with_stroke(stroke_col, 0.45)
            .with_double_sided(true),
        );
        scene.push_face(
            Face3D::new(
                vec![center_bot, center_top, arc_top[steps], arc_bot[steps]],
                base_col,
            )
            .with_stroke(stroke_col, 0.45)
            .with_double_sided(true),
        );

        let pct = (val / total) * 100.0;
        let lbl = if slice.label.is_empty() {
            format!("{pct:.1}%")
        } else {
            format!("{} ({pct:.1}%)", slice.label)
        };
        label_anchors.push((
            Vec3::new(
                ox + (radius * 1.18) * mid_a.cos(),
                half_h + 0.04,
                oz + (radius * 1.18) * mid_a.sin(),
            ),
            lbl,
        ));
    }

    cmds.extend(scene.render(camera, viewport));

    // Place slice labels
    for (anchor, text) in label_anchors {
        let p = camera.project_point(anchor, viewport);
        let tw = estimate_text_width(&text, 8.5);
        let tx = (p.x - tw * 0.5).clamp(
            viewport.x + 2.0,
            (viewport.x + viewport.width - tw).max(viewport.x + 2.0),
        );
        let ty =
            p.y.clamp(viewport.y + 10.0, viewport.y + viewport.height - 4.0);
        cmds.push(make_text_cmd(
            tx,
            ty,
            text,
            8.5,
            false,
            PaintColor::rgb(30, 41, 59),
        ));
    }

    cmds
}

/// Elevation color ramp for 3D Surface charts (`t in [0.0, 1.0]`).
pub fn elevation_ramp_color(t: f64) -> PaintColor {
    let k = t.clamp(0.0, 1.0);
    let stops = [
        (0.0, PaintColor::rgb(30, 64, 175)),   // Deep blue
        (0.25, PaintColor::rgb(14, 165, 233)), // Cyan
        (0.50, PaintColor::rgb(34, 197, 94)),  // Green
        (0.75, PaintColor::rgb(250, 204, 21)), // Yellow
        (1.0, PaintColor::rgb(220, 38, 38)),   // Red
    ];
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if k <= t1 {
            let u = (k - t0) / (t1 - t0).max(1e-9);
            return c0.lerp(c1, u);
        }
    }
    stops[stops.len() - 1].1
}

/// Render a 3D Surface chart heightfield mesh (`heights[z][x]`) with elevation coloring,
/// Lambert shading, and Painter's Algorithm sorting (or wireframe mode).
pub fn render_3d_surface_chart(
    grid: &SurfaceGrid3D,
    camera: &Camera3D,
    viewport: RectPx,
    wireframe: bool,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    if viewport.width <= 1.0 || viewport.height <= 1.0 {
        return cmds;
    }

    cmds.push(PaintCommand::FillRect {
        rect: viewport,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });
    cmds.push(PaintCommand::StrokeRect {
        rect: viewport,
        stroke: StrokeStyle::solid(0.8),
        color: PaintColor::rgb(203, 213, 225),
    });

    let rows = grid.heights.len();
    let cols = grid.heights.iter().map(Vec::len).min().unwrap_or(0);
    if rows < 2 || cols < 2 {
        return cmds;
    }

    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for row in &grid.heights {
        for &v in row.iter().take(cols) {
            if v.is_finite() {
                min_v = min_v.min(v);
                max_v = max_v.max(v);
            }
        }
    }
    if !min_v.is_finite() || !max_v.is_finite() {
        return cmds;
    }
    let span = (max_v - min_v).max(1e-9);

    let x_min = -1.0;
    let x_max = 1.0;
    let y_min = -0.8;
    let y_max = 0.8;
    let z_min = -0.8;
    let z_max = 0.8;

    let pt = |zi: usize, xi: usize| -> (Vec3, f64) {
        let u = (xi as f64) / ((cols - 1) as f64);
        let w = (zi as f64) / ((rows - 1) as f64);
        let val = grid.heights[zi][xi];
        let norm = if val.is_finite() {
            ((val - min_v) / span).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (
            Vec3::new(
                x_min + u * (x_max - x_min),
                y_min + norm * (y_max - y_min),
                z_min + w * (z_max - z_min),
            ),
            norm,
        )
    };

    let mut scene = Scene3D::new();
    add_chart_walls(&mut scene, x_min, x_max, y_min, y_max, z_min, z_max);

    for zi in 0..(rows - 1) {
        for xi in 0..(cols - 1) {
            let (p00, n00) = pt(zi, xi);
            let (p10, n10) = pt(zi, xi + 1);
            let (p11, n11) = pt(zi + 1, xi + 1);
            let (p01, n01) = pt(zi + 1, xi);

            let avg_norm = 0.25 * (n00 + n10 + n11 + n01);
            let fill_col = if wireframe {
                PaintColor::rgba(255, 255, 255, 32)
            } else {
                elevation_ramp_color(avg_norm)
            };
            let stroke_col = if wireframe {
                elevation_ramp_color(avg_norm)
            } else {
                fill_col.darken(0.32)
            };

            // Outward normal +Y when CCW viewed from above: p00 -> p01 -> p11 -> p10
            scene.push_face(
                Face3D::new(vec![p00, p01, p11, p10], fill_col)
                    .with_stroke(stroke_col, if wireframe { 1.1 } else { 0.45 })
                    .with_double_sided(true),
            );
        }
    }

    cmds.extend(scene.render(camera, viewport));
    cmds
}

/// Dispatch a parsed [`ChartModel`] whose primary plot is 3D (`Column3D`, `Bar3D`, `Pie3D`,
/// `Surface3D`) directly through the true 3D perspective/orthographic camera engine.
pub fn render_chart_model_3d(model: &ChartModel, viewport: RectPx) -> Vec<PaintCommand> {
    let theme = ChartTheme::for_model(model);
    let camera = model
        .view_3d
        .as_ref()
        .map(Camera3D::from)
        .unwrap_or_default();
    let Some(plot) = model.plots.first() else {
        return Vec::new();
    };
    let categories = model.primary_categories().to_vec();

    match plot.family {
        ChartFamily::Column3D => {
            let series: Vec<Series3D> = plot
                .series
                .iter()
                .enumerate()
                .map(|(i, s)| Series3D {
                    name: s.name.clone(),
                    values: s.values.iter().map(|v| v.unwrap_or(0.0)).collect(),
                    color: theme
                        .resolve_shape_fill_color(&s.sp_pr)
                        .map(PaintColor::from)
                        .or_else(|| Some(PaintColor::from(theme.series_color(i)))),
                })
                .collect();
            render_3d_column_chart(
                &series,
                &categories,
                &camera,
                viewport,
                &BarChart3DConfig {
                    title: model.effective_title(),
                    grouping: plot.grouping,
                    shape: plot.bar_shape,
                    ..BarChart3DConfig::default()
                },
                &theme,
            )
        }
        ChartFamily::Bar3D => {
            let series: Vec<Series3D> = plot
                .series
                .iter()
                .enumerate()
                .map(|(i, s)| Series3D {
                    name: s.name.clone(),
                    values: s.values.iter().map(|v| v.unwrap_or(0.0)).collect(),
                    color: theme
                        .resolve_shape_fill_color(&s.sp_pr)
                        .map(PaintColor::from)
                        .or_else(|| Some(PaintColor::from(theme.series_color(i)))),
                })
                .collect();
            render_3d_bar_chart(
                &series,
                &categories,
                &camera,
                viewport,
                &BarChart3DConfig {
                    title: model.effective_title(),
                    grouping: plot.grouping,
                    shape: plot.bar_shape,
                    ..BarChart3DConfig::default()
                },
                &theme,
            )
        }
        ChartFamily::Pie3D => {
            let Some(ser) = plot.series.first() else {
                return Vec::new();
            };
            let slices: Vec<PieSlice3D> = ser
                .values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let pt_override = ser.data_points.iter().find(|dp| dp.idx == i);
                    let explosion = pt_override
                        .and_then(|dp| dp.explosion)
                        .or(ser.explosion)
                        .unwrap_or(0.0)
                        / 100.0;
                    let color = pt_override
                        .and_then(|dp| theme.resolve_shape_fill_color(&dp.sp_pr))
                        .map(PaintColor::from)
                        .or_else(|| Some(PaintColor::from(theme.series_color(i))));
                    PieSlice3D {
                        label: ser.categories.get(i).cloned().unwrap_or_default(),
                        value: v.unwrap_or(0.0),
                        color,
                        explosion,
                    }
                })
                .collect();
            let pie_cam = Camera3D {
                rot_x_deg: camera.rot_x_deg.max(25.0),
                ..camera
            };
            render_3d_pie_chart(&slices, &pie_cam, viewport, 0.28, 64, &theme)
        }
        ChartFamily::Surface3D | ChartFamily::Surface => {
            let heights: Vec<Vec<f64>> = plot
                .series
                .iter()
                .map(|s| s.values.iter().map(|v| v.unwrap_or(0.0)).collect())
                .collect();
            let z_labels: Vec<String> = plot.series.iter().map(|s| s.name.clone()).collect();
            let grid = SurfaceGrid3D {
                x_labels: categories,
                z_labels,
                heights,
                title: model.effective_title(),
            };
            render_3d_surface_chart(&grid, &camera, viewport, plot.wireframe)
        }
        _ => Vec::new(),
    }
}
