//! Full DrawingML / Hancom Visual Effects, 3D Camera Projection, 12-Profile Bevel
//! Shading, and Phong / Blinn-Phong Multi-Light Rig Engine.
//!
//! Pure deterministic, `wasm32`-safe vector/analytical geometry emitting structurally valid
//! Paint IR v2 (`PaintCommand` & `LayerNode`):
//! - Outer, inner (`EvenOdd` clipped inverse mask), and perspective drop shadows
//! - Glossy floor reflection (`fade_start`, `fade_end`, `blur`, `distance`, `size_ratio`)
//! - Outer glow halos & soft-edge alpha feathering rings
//! - 3D orthographic & perspective FOV camera projection with Euler `yaw`/`pitch`/`roll`
//! - All 12 DrawingML bevel profiles (`Circle`, `RelaxedInset`, `Cross`, `CoolSlant`,
//!   `Angle`, `SoftRound`, `Convex`, `Slope`, `Divot`, `Riblet`, `HardEdge`, `ArtDeco`)
//!   with analytical top & bottom normal calculation
//! - All 6 DrawingML light rigs (`ThreePt`, `Balanced`, `Harsh`, `Soft`, `Morning`, `Flood`)
//!   evaluated via Phong & Blinn-Phong multi-light shading.

use crate::paint::{
    BlendMode, ClipShape, FillRule, GroupMetadata, LayerNode, LineJoin, PaintBrush, PaintColor,
    PaintCommand, PathVerb, SemanticRole, StrokeStyle, Transform2D, VectorPath,
};
use crate::renderer::shapes::render_pro::fill_stroke_pro::offset_vector_path_parallel;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};

// ── 3D Vector & Matrix Math ──────────────────────────────────────────────────

/// 3D Cartesian vector / point in right-handed shape space (`+X` right, `+Y` down, `+Z` toward viewer).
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
    pub const UNIT_Z: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    #[inline]
    pub fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    pub fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    #[inline]
    pub fn length(self) -> f64 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len.is_finite() && len > 1e-12 {
            self.scale(1.0 / len)
        } else {
            Self::UNIT_Z
        }
    }

    /// Reflect incident vector `self` around unit normal `n`: `I - 2 * dot(I, N) * N`.
    #[inline]
    pub fn reflect(self, n: Self) -> Self {
        let d = 2.0 * self.dot(n);
        self.sub(n.scale(d))
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

/// Row-major 4×4 affine / projective transformation matrix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Mat4 {
    pub m: [[f64; 4]; 4],
}

impl Default for Mat4 {
    fn default() -> Self {
        Self::identity()
    }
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

    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, rhs: Self) -> Self {
        let mut out = [[0.0; 4]; 4];
        for (i, out_row) in out.iter_mut().enumerate() {
            for (j, cell) in out_row.iter_mut().enumerate() {
                *cell = self.m[i][0] * rhs.m[0][j]
                    + self.m[i][1] * rhs.m[1][j]
                    + self.m[i][2] * rhs.m[2][j]
                    + self.m[i][3] * rhs.m[3][j];
            }
        }
        Self { m: out }
    }

    pub fn rotate_x(rad: f64) -> Self {
        let (s, c) = rad.sin_cos();
        Self {
            m: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, c, -s, 0.0],
                [0.0, s, c, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    pub fn rotate_y(rad: f64) -> Self {
        let (s, c) = rad.sin_cos();
        Self {
            m: [
                [c, 0.0, s, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [-s, 0.0, c, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    pub fn rotate_z(rad: f64) -> Self {
        let (s, c) = rad.sin_cos();
        Self {
            m: [
                [c, -s, 0.0, 0.0],
                [s, c, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Compose intrinsic Euler rotation `R_z(roll) * R_y(yaw) * R_x(pitch)` from degrees.
    pub fn from_euler_deg(yaw_deg: f64, pitch_deg: f64, roll_deg: f64) -> Self {
        let rx = Self::rotate_x(sanitize_f64(pitch_deg, 0.0).to_radians());
        let ry = Self::rotate_y(sanitize_f64(yaw_deg, 0.0).to_radians());
        let rz = Self::rotate_z(sanitize_f64(roll_deg, 0.0).to_radians());
        rz.mul(ry).mul(rx)
    }

    /// Transform a 3D point `(x, y, z, 1)`.
    pub fn transform_point(self, p: Vec3) -> Vec3 {
        let x = self.m[0][0] * p.x + self.m[0][1] * p.y + self.m[0][2] * p.z + self.m[0][3];
        let y = self.m[1][0] * p.x + self.m[1][1] * p.y + self.m[1][2] * p.z + self.m[1][3];
        let z = self.m[2][0] * p.x + self.m[2][1] * p.y + self.m[2][2] * p.z + self.m[2][3];
        Vec3::new(x, y, z)
    }

    /// Transform a 3D direction/normal vector `(x, y, z, 0)`.
    pub fn transform_dir(self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.m[0][0] * v.x + self.m[0][1] * v.y + self.m[0][2] * v.z,
            self.m[1][0] * v.x + self.m[1][1] * v.y + self.m[1][2] * v.z,
            self.m[2][0] * v.x + self.m[2][1] * v.y + self.m[2][2] * v.z,
        )
    }
}

#[inline]
fn sanitize_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

// ── 3D Perspective & Orthographic Camera ─────────────────────────────────────

/// Camera projection model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectionMode {
    #[default]
    Orthographic,
    Perspective,
}

/// Curated DrawingML `<a:camera prst="...">` presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CameraPreset {
    #[default]
    OrthographicFront,
    IsometricTopUp,
    IsometricLeftDown,
    IsometricRightUp,
    PerspectiveFront,
    PerspectiveRelaxed,
    PerspectiveHeroic,
    ObliqueTopRight,
}

/// Complete 3D camera specification supporting orthographic and perspective FOV projection
/// with Euler `yaw_deg`, `pitch_deg`, and `roll_deg`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Camera3DSpec {
    pub mode: ProjectionMode,
    /// Horizontal/vertical field of view in degrees (used in `Perspective` mode, clamped `[10, 120]`).
    pub fov_deg: f64,
    /// Camera distance from pivot plane along `+Z` (in px; `<= 0` derives automatically from shape size).
    pub camera_distance_px: f64,
    /// Rotation about Y axis in degrees.
    pub yaw_deg: f64,
    /// Rotation about X axis in degrees.
    pub pitch_deg: f64,
    /// Rotation about Z axis in degrees.
    pub roll_deg: f64,
    /// Optional uniform zoom multiplier (`1.0` default).
    pub zoom: f64,
}

impl Default for Camera3DSpec {
    fn default() -> Self {
        Self::from_preset(CameraPreset::OrthographicFront)
    }
}

impl Camera3DSpec {
    pub fn from_preset(preset: CameraPreset) -> Self {
        match preset {
            CameraPreset::OrthographicFront => Self {
                mode: ProjectionMode::Orthographic,
                fov_deg: 45.0,
                camera_distance_px: 600.0,
                yaw_deg: 0.0,
                pitch_deg: 0.0,
                roll_deg: 0.0,
                zoom: 1.0,
            },
            CameraPreset::IsometricTopUp => Self {
                mode: ProjectionMode::Orthographic,
                fov_deg: 45.0,
                camera_distance_px: 650.0,
                yaw_deg: 32.0,
                pitch_deg: -28.0,
                roll_deg: 0.0,
                zoom: 1.0,
            },
            CameraPreset::IsometricLeftDown => Self {
                mode: ProjectionMode::Orthographic,
                fov_deg: 45.0,
                camera_distance_px: 650.0,
                yaw_deg: -35.0,
                pitch_deg: 24.0,
                roll_deg: 0.0,
                zoom: 1.0,
            },
            CameraPreset::IsometricRightUp => Self {
                mode: ProjectionMode::Orthographic,
                fov_deg: 45.0,
                camera_distance_px: 650.0,
                yaw_deg: 35.0,
                pitch_deg: -22.0,
                roll_deg: 6.0,
                zoom: 1.0,
            },
            CameraPreset::PerspectiveFront => Self {
                mode: ProjectionMode::Perspective,
                fov_deg: 45.0,
                camera_distance_px: 520.0,
                yaw_deg: 0.0,
                pitch_deg: 0.0,
                roll_deg: 0.0,
                zoom: 1.0,
            },
            CameraPreset::PerspectiveRelaxed => Self {
                mode: ProjectionMode::Perspective,
                fov_deg: 48.0,
                camera_distance_px: 480.0,
                yaw_deg: -16.0,
                pitch_deg: -18.0,
                roll_deg: 0.0,
                zoom: 1.0,
            },
            CameraPreset::PerspectiveHeroic => Self {
                mode: ProjectionMode::Perspective,
                fov_deg: 60.0,
                camera_distance_px: 400.0,
                yaw_deg: 24.0,
                pitch_deg: -14.0,
                roll_deg: -4.0,
                zoom: 1.0,
            },
            CameraPreset::ObliqueTopRight => Self {
                mode: ProjectionMode::Orthographic,
                fov_deg: 45.0,
                camera_distance_px: 600.0,
                yaw_deg: 22.0,
                pitch_deg: -18.0,
                roll_deg: 0.0,
                zoom: 1.0,
            },
        }
    }

    pub fn rotation_matrix(&self) -> Mat4 {
        Mat4::from_euler_deg(self.yaw_deg, self.pitch_deg, self.roll_deg)
    }

    pub fn is_flat_front(&self) -> bool {
        self.yaw_deg.abs() <= 1e-4 && self.pitch_deg.abs() <= 1e-4 && self.roll_deg.abs() <= 1e-4
    }
}

/// Result of projecting a 3D point through [`Camera3DSpec`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectedPoint {
    pub x: f64,
    pub y: f64,
    /// Depth along camera space `+Z` (larger = closer to viewer).
    pub depth_z: f64,
    /// Perspective scale factor (`1.0` for orthographic, `focal / dist` for perspective).
    pub scale: f64,
}

/// Project a 3D world point around `pivot` using `camera`.
///
/// Guarantees finite coordinates even if a point approaches or passes behind the camera plane.
pub fn project_point_3d(point: Vec3, pivot: Vec3, camera: &Camera3DSpec) -> ProjectedPoint {
    let rot = camera.rotation_matrix();
    let local = point.sub(pivot);
    let rotated = rot.transform_point(local);
    let zoom = sanitize_f64(camera.zoom, 1.0).clamp(0.1, 10.0);

    let scale = match camera.mode {
        ProjectionMode::Orthographic => zoom,
        ProjectionMode::Perspective => {
            let fov_rad = sanitize_f64(camera.fov_deg, 45.0)
                .clamp(10.0, 120.0)
                .to_radians();
            let base_dist =
                if camera.camera_distance_px.is_finite() && camera.camera_distance_px > 20.0 {
                    camera.camera_distance_px
                } else {
                    500.0
                };
            // Focal normalization so objects at z = 0 keep unity scale at fov = 45 deg.
            let focal_factor = (22.5_f64.to_radians()).tan() / (fov_rad * 0.5).tan();
            let eff_dist = (base_dist - rotated.z).max(base_dist * 0.15);
            ((base_dist / eff_dist) * focal_factor * zoom).clamp(0.05, 8.0)
        }
    };

    ProjectedPoint {
        x: pivot.x + rotated.x * scale,
        y: pivot.y + rotated.y * scale,
        depth_z: rotated.z,
        scale,
    }
}

/// Project an entire 2D [`VectorPath`] lying on plane `z = z_plane` through `camera` around `pivot`.
pub fn project_path_3d(
    path: &VectorPath,
    pivot: Vec3,
    z_plane: f64,
    camera: &Camera3DSpec,
) -> VectorPath {
    if path.is_empty() {
        return VectorPath::new();
    }
    let proj = |x: f64, y: f64| -> (f64, f64) {
        let p = project_point_3d(Vec3::new(x, y, z_plane), pivot, camera);
        (p.x, p.y)
    };
    let mut out = VectorPath::with_capacity(path.len());
    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                let (px, py) = proj(x, y);
                out.move_to(px, py);
            }
            PathVerb::LineTo { x, y } => {
                let (px, py) = proj(x, y);
                out.line_to(px, py);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let (px1, py1) = proj(x1, y1);
                let (px, py) = proj(x, y);
                out.quad_to(px1, py1, px, py);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let (px1, py1) = proj(x1, y1);
                let (px2, py2) = proj(x2, y2);
                let (px, py) = proj(x, y);
                out.cubic_to(px1, py1, px2, py2, px, py);
            }
            PathVerb::Close => {
                out.close();
            }
        }
    }
    out
}

// ── 12 DrawingML Bevel Profiles & Analytical Normal Shading ──────────────────

/// All 12 ECMA-376 DrawingML `ST_BevelPresetType` bevel cross-section profiles.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum BevelProfileKind {
    #[default]
    Circle,
    RelaxedInset,
    Cross,
    CoolSlant,
    Angle,
    SoftRound,
    Convex,
    Slope,
    Divot,
    Riblet,
    HardEdge,
    ArtDeco,
}

impl BevelProfileKind {
    /// Complete catalog of all 12 bevel profiles.
    pub const ALL: [Self; 12] = [
        Self::Circle,
        Self::RelaxedInset,
        Self::Cross,
        Self::CoolSlant,
        Self::Angle,
        Self::SoftRound,
        Self::Convex,
        Self::Slope,
        Self::Divot,
        Self::Riblet,
        Self::HardEdge,
        Self::ArtDeco,
    ];

    pub const fn ooxml_name(self) -> &'static str {
        match self {
            Self::Circle => "circle",
            Self::RelaxedInset => "relaxedInset",
            Self::Cross => "cross",
            Self::CoolSlant => "coolSlant",
            Self::Angle => "angle",
            Self::SoftRound => "softRound",
            Self::Convex => "convex",
            Self::Slope => "slope",
            Self::Divot => "divot",
            Self::Riblet => "riblet",
            Self::HardEdge => "hardEdge",
            Self::ArtDeco => "artDeco",
        }
    }

    /// Evaluate normalized bevel height `h(t) ∈ [0, 1]` at inward parameter `t ∈ [0, 1]`
    /// (`t = 0` at outer perimeter edge, `t = 1` at flat inner plateau).
    pub fn height_at(self, t: f64) -> f64 {
        let u = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self {
            Self::Circle => {
                // Quarter circle: h(t) = sqrt(1 - (1 - t)^2)
                let omt = 1.0 - u;
                (1.0 - omt * omt).max(0.0).sqrt()
            }
            Self::RelaxedInset => {
                // Gentle recessed plateau lip: smoothstep followed by slight shelf
                let s = u * u * (3.0 - 2.0 * u);
                0.75 * s + 0.25 * u
            }
            Self::Cross => {
                // Two-tier stepped cross-section
                if u < 0.35 {
                    (u / 0.35) * 0.55
                } else if u < 0.65 {
                    0.55
                } else {
                    0.55 + ((u - 0.65) / 0.35) * 0.45
                }
            }
            Self::CoolSlant => {
                // Sleek 65% steep ramp then flat bevel terrace
                if u < 0.65 { (u / 0.65).powf(0.85) } else { 1.0 }
            }
            Self::Angle => {
                // Pure linear 45-degree chamfer
                u
            }
            Self::SoftRound => {
                // Smooth half-cosine S-curve
                0.5 * (1.0 - (u * PI).cos())
            }
            Self::Convex => {
                // Parabolic dome bulging slightly above plateau
                let dome = 1.0 - (1.0 - u) * (1.0 - u);
                (dome * 1.06).min(1.0)
            }
            Self::Slope => {
                // Concave-to-convex architectural ogee slope
                let sq = u * u;
                sq / (sq + (1.0 - u) * (1.0 - u)).max(1e-9)
            }
            Self::Divot => {
                // Recessed groove dip before rising to plateau
                let dip = -(u * PI).sin() * 0.22;
                (u + dip).clamp(0.0, 1.0)
            }
            Self::Riblet => {
                // Multi-ridge scalloped molding (2.5 wave crests)
                let wave = (u * 2.5 * TAU).sin() * 0.12;
                (u + wave).clamp(0.0, 1.0)
            }
            Self::HardEdge => {
                // Crisp near-vertical outer wall with sharp inner crease
                if u < 0.15 {
                    (u / 0.15) * 0.92
                } else {
                    0.92 + ((u - 0.15) / 0.85) * 0.08
                }
            }
            Self::ArtDeco => {
                // Triple-stepped architectural cornice
                if u < 0.28 {
                    (u / 0.28) * 0.35
                } else if u < 0.40 {
                    0.35
                } else if u < 0.68 {
                    0.35 + ((u - 0.40) / 0.28) * 0.35
                } else if u < 0.80 {
                    0.70
                } else {
                    0.70 + ((u - 0.80) / 0.20) * 0.30
                }
            }
        }
    }

    /// Numerical derivative `dh/dt` at `t ∈ [0, 1]`, bounded safely for smooth normal shading.
    pub fn slope_at(self, t: f64) -> f64 {
        const H: f64 = 1e-3;
        let u0 = (t - H).clamp(0.0, 1.0);
        let u1 = (t + H).clamp(0.0, 1.0);
        let du = (u1 - u0).max(1e-6);
        ((self.height_at(u1) - self.height_at(u0)) / du).clamp(-8.0, 8.0)
    }
}

/// Top or bottom bevel configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BevelSurfaceSpec {
    pub profile: BevelProfileKind,
    /// Horizontal width of the bevel rim in px.
    pub width_px: f64,
    /// Vertical relief height of the bevel in px.
    pub height_px: f64,
}

impl Default for BevelSurfaceSpec {
    fn default() -> Self {
        Self {
            profile: BevelProfileKind::Circle,
            width_px: 6.0,
            height_px: 4.0,
        }
    }
}

/// Compute the 3D unit surface normal at inward parameter `t ∈ [0, 1]` along an edge whose
/// outward 2D unit normal is `(edge_nx, edge_ny)`.
///
/// For top bevels (`is_bottom = false`), the normal tilts toward `+Z`; for bottom bevels
/// (`is_bottom = true`), the Z component flips toward `-Z`.
pub fn compute_bevel_normal(
    edge_nx: f64,
    edge_ny: f64,
    t: f64,
    spec: BevelSurfaceSpec,
    is_bottom: bool,
) -> Vec3 {
    let w = spec.width_px.max(0.5);
    let h = spec.height_px.max(0.0);
    let slope = spec.profile.slope_at(t) * (h / w);
    let z_sign = if is_bottom { -1.0 } else { 1.0 };
    Vec3::new(edge_nx * slope, edge_ny * slope, z_sign).normalize()
}

// ── Phong / Blinn-Phong Multi-Light Rig ──────────────────────────────────────

/// All 6 canonical DrawingML `<a:lightRig>` lighting configurations.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum LightRigKind {
    #[default]
    ThreePt,
    Balanced,
    Harsh,
    Soft,
    Morning,
    Flood,
}

impl LightRigKind {
    pub const ALL: [Self; 6] = [
        Self::ThreePt,
        Self::Balanced,
        Self::Harsh,
        Self::Soft,
        Self::Morning,
        Self::Flood,
    ];

    pub const fn ooxml_name(self) -> &'static str {
        match self {
            Self::ThreePt => "threePt",
            Self::Balanced => "balanced",
            Self::Harsh => "harsh",
            Self::Soft => "soft",
            Self::Morning => "morning",
            Self::Flood => "flood",
        }
    }
}

/// Single directional light source inside a [`LightRig3D`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LightSource3D {
    /// Direction *toward* the light source (will be normalized).
    pub direction: Vec3,
    /// RGB tint of the light in `[0.0, 1.5]`.
    pub color: [f64; 3],
    /// Scalar intensity multiplier.
    pub intensity: f64,
}

/// Multi-light studio rig combining ambient fill and directional key/fill/rim lights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LightRig3D {
    pub kind: LightRigKind,
    pub ambient_intensity: f64,
    pub ambient_color: [f64; 3],
    pub lights: Vec<LightSource3D>,
    /// Optional azimuthal rotation of the entire light rig in degrees.
    pub rotation_deg: f64,
}

impl LightRig3D {
    /// Construct one of the 6 canonical DrawingML studio lighting rigs.
    pub fn from_kind(kind: LightRigKind) -> Self {
        match kind {
            LightRigKind::ThreePt => Self {
                kind,
                ambient_intensity: 0.24,
                ambient_color: [1.0, 1.0, 1.0],
                lights: vec![
                    LightSource3D {
                        direction: Vec3::new(-0.58, -0.58, 0.58).normalize(),
                        color: [1.0, 0.99, 0.96],
                        intensity: 0.90,
                    },
                    LightSource3D {
                        direction: Vec3::new(0.65, -0.20, 0.72).normalize(),
                        color: [0.88, 0.94, 1.0],
                        intensity: 0.42,
                    },
                    LightSource3D {
                        direction: Vec3::new(0.20, 0.75, 0.62).normalize(),
                        color: [0.95, 0.95, 1.0],
                        intensity: 0.30,
                    },
                ],
                rotation_deg: 0.0,
            },
            LightRigKind::Balanced => Self {
                kind,
                ambient_intensity: 0.32,
                ambient_color: [1.0, 1.0, 1.0],
                lights: vec![
                    LightSource3D {
                        direction: Vec3::new(-0.45, -0.50, 0.74).normalize(),
                        color: [1.0, 1.0, 1.0],
                        intensity: 0.75,
                    },
                    LightSource3D {
                        direction: Vec3::new(0.50, 0.40, 0.76).normalize(),
                        color: [0.96, 0.98, 1.0],
                        intensity: 0.45,
                    },
                ],
                rotation_deg: 0.0,
            },
            LightRigKind::Harsh => Self {
                kind,
                ambient_intensity: 0.12,
                ambient_color: [0.95, 0.95, 1.0],
                lights: vec![
                    LightSource3D {
                        direction: Vec3::new(-0.72, -0.62, 0.32).normalize(),
                        color: [1.05, 1.02, 0.98],
                        intensity: 1.20,
                    },
                    LightSource3D {
                        direction: Vec3::new(0.55, 0.50, 0.66).normalize(),
                        color: [0.75, 0.82, 0.95],
                        intensity: 0.22,
                    },
                ],
                rotation_deg: 0.0,
            },
            LightRigKind::Soft => Self {
                kind,
                ambient_intensity: 0.46,
                ambient_color: [1.0, 0.99, 0.98],
                lights: vec![
                    LightSource3D {
                        direction: Vec3::new(-0.35, -0.45, 0.82).normalize(),
                        color: [1.0, 0.98, 0.96],
                        intensity: 0.52,
                    },
                    LightSource3D {
                        direction: Vec3::new(0.42, -0.35, 0.84).normalize(),
                        color: [0.96, 0.98, 1.0],
                        intensity: 0.38,
                    },
                ],
                rotation_deg: 0.0,
            },
            LightRigKind::Morning => Self {
                kind,
                ambient_intensity: 0.28,
                ambient_color: [1.0, 0.94, 0.86],
                lights: vec![
                    LightSource3D {
                        direction: Vec3::new(-0.82, -0.38, 0.42).normalize(),
                        color: [1.06, 0.92, 0.76],
                        intensity: 0.95,
                    },
                    LightSource3D {
                        direction: Vec3::new(0.30, -0.60, 0.74).normalize(),
                        color: [0.85, 0.92, 1.0],
                        intensity: 0.32,
                    },
                ],
                rotation_deg: 0.0,
            },
            LightRigKind::Flood => Self {
                kind,
                ambient_intensity: 0.54,
                ambient_color: [1.0, 1.0, 1.0],
                lights: vec![
                    LightSource3D {
                        direction: Vec3::new(0.0, -0.25, 0.97).normalize(),
                        color: [1.0, 1.0, 1.0],
                        intensity: 0.62,
                    },
                    LightSource3D {
                        direction: Vec3::new(-0.45, 0.30, 0.84).normalize(),
                        color: [0.98, 0.98, 1.0],
                        intensity: 0.28,
                    },
                ],
                rotation_deg: 0.0,
            },
        }
    }
}

/// Surface reflectance material preset (`<a:sp3d prstMaterial="...">`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceMaterial3D {
    pub ambient_k: f64,
    pub diffuse_k: f64,
    pub specular_k: f64,
    pub shininess: f64,
    /// Metallicity `[0.0, 1.0]` tinting specular reflections by the base albedo color.
    pub metallic: f64,
    /// Use Blinn-Phong half-vector (`true`) or classic Phong reflection vector (`false`).
    pub blinn_phong: bool,
}

impl Default for SurfaceMaterial3D {
    fn default() -> Self {
        Self::plastic()
    }
}

impl SurfaceMaterial3D {
    pub const fn matte() -> Self {
        Self {
            ambient_k: 0.95,
            diffuse_k: 0.90,
            specular_k: 0.08,
            shininess: 8.0,
            metallic: 0.0,
            blinn_phong: true,
        }
    }

    pub const fn plastic() -> Self {
        Self {
            ambient_k: 0.88,
            diffuse_k: 0.85,
            specular_k: 0.38,
            shininess: 32.0,
            metallic: 0.0,
            blinn_phong: true,
        }
    }

    pub const fn metal() -> Self {
        Self {
            ambient_k: 0.65,
            diffuse_k: 0.55,
            specular_k: 0.85,
            shininess: 64.0,
            metallic: 0.85,
            blinn_phong: true,
        }
    }

    pub const fn warm_matte() -> Self {
        Self {
            ambient_k: 1.0,
            diffuse_k: 0.82,
            specular_k: 0.12,
            shininess: 12.0,
            metallic: 0.05,
            blinn_phong: true,
        }
    }
}

/// Evaluate Phong or Blinn-Phong multi-light shading for `base_color` at surface `normal`
/// viewed from `view_dir` under `rig` and `material`.
pub fn shade_surface_3d(
    base_color: PaintColor,
    normal: Vec3,
    view_dir: Vec3,
    rig: &LightRig3D,
    material: &SurfaceMaterial3D,
) -> PaintColor {
    let n = normal.normalize();
    let v = view_dir.normalize();
    let rot_z = if rig.rotation_deg.abs() > 1e-6 {
        Mat4::rotate_z(rig.rotation_deg.to_radians())
    } else {
        Mat4::identity()
    };

    let base_rgb = [
        f64::from(base_color.r) / 255.0,
        f64::from(base_color.g) / 255.0,
        f64::from(base_color.b) / 255.0,
    ];
    let mut accum = [
        base_rgb[0] * rig.ambient_color[0] * rig.ambient_intensity * material.ambient_k,
        base_rgb[1] * rig.ambient_color[1] * rig.ambient_intensity * material.ambient_k,
        base_rgb[2] * rig.ambient_color[2] * rig.ambient_intensity * material.ambient_k,
    ];

    let shininess = material.shininess.clamp(1.0, 256.0);
    let metal = material.metallic.clamp(0.0, 1.0);

    for light in &rig.lights {
        let l = rot_z.transform_dir(light.direction).normalize();
        let n_dot_l = n.dot(l).max(0.0);
        if n_dot_l <= 0.0 {
            continue;
        }
        let spec_term = if material.blinn_phong {
            let h = l.add(v).normalize();
            n.dot(h).max(0.0).powf(shininess)
        } else {
            let r = l.scale(-1.0).reflect(n).normalize();
            r.dot(v).max(0.0).powf(shininess * 0.5)
        };
        let intensity = light.intensity.max(0.0);
        for ch in 0..3 {
            let diff = base_rgb[ch] * n_dot_l * material.diffuse_k;
            let spec_tint = (1.0 - metal) + base_rgb[ch] * metal;
            let spec = spec_tint * spec_term * material.specular_k;
            accum[ch] += light.color[ch] * intensity * (diff + spec);
        }
    }

    PaintColor::rgba(
        (accum[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (accum[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (accum[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        base_color.a,
    )
}

// ── Drop Shadows (Outer / Inner / Perspective) ───────────────────────────────

/// Outer soft drop shadow specification.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OuterShadowProSpec {
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur_radius: f64,
    pub spread_px: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub color: PaintColor,
    pub rings: usize,
}

impl Default for OuterShadowProSpec {
    fn default() -> Self {
        Self {
            offset_x: 4.0,
            offset_y: 5.0,
            blur_radius: 8.0,
            spread_px: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            color: PaintColor::rgba(15, 23, 42, 96),
            rings: 5,
        }
    }
}

/// Inner clipped shadow specification (DrawingML `<a:innerShdw>`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InnerShadowProSpec {
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur_radius: f64,
    pub color: PaintColor,
    pub rings: usize,
}

impl Default for InnerShadowProSpec {
    fn default() -> Self {
        Self {
            offset_x: 3.0,
            offset_y: 3.0,
            blur_radius: 6.0,
            color: PaintColor::rgba(15, 23, 42, 110),
            rings: 4,
        }
    }
}

/// Perspective ground-plane drop shadow specification.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerspectiveShadowProSpec {
    pub skew_x_deg: f64,
    pub scale_y: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur_radius: f64,
    pub color: PaintColor,
    pub rings: usize,
}

impl Default for PerspectiveShadowProSpec {
    fn default() -> Self {
        Self {
            skew_x_deg: -32.0,
            scale_y: 0.42,
            offset_x: 6.0,
            offset_y: 4.0,
            blur_radius: 7.0,
            color: PaintColor::rgba(15, 23, 42, 85),
            rings: 4,
        }
    }
}

/// Emit soft multi-ring outer drop shadow behind `path`.
pub fn emit_outer_shadow_pro(
    path: &VectorPath,
    fill_rule: FillRule,
    bounds: RectPx,
    spec: &OuterShadowProSpec,
    out: &mut Vec<PaintCommand>,
) {
    if path.is_empty() || spec.color.a == 0 {
        return;
    }
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    let sx = sanitize_f64(spec.scale_x, 1.0).clamp(0.2, 2.5);
    let sy = sanitize_f64(spec.scale_y, 1.0).clamp(0.2, 2.5);
    let dx = sanitize_f64(spec.offset_x, 0.0);
    let dy = sanitize_f64(spec.offset_y, 0.0);
    let blur = sanitize_f64(spec.blur_radius, 0.0).max(0.0);
    let spread = sanitize_f64(spec.spread_px, 0.0);
    let rings = if blur > 0.25 {
        spec.rings.clamp(2, 10)
    } else {
        1
    };

    let base_m = Transform2D::translate(cx + dx, cy + dy)
        .compose(&Transform2D::scale(sx, sy))
        .compose(&Transform2D::translate(-cx, -cy));
    let shifted = path.transform(&base_m);

    // Emit from widest/faintest outer halo inward to darkest core so SrcOver blends smoothly.
    let mut weight_sum = 0.0;
    let weights: Vec<f64> = (0..rings)
        .map(|i| {
            let t = ((i + 1) as f64) / (rings as f64);
            let w = t * t;
            weight_sum += w;
            w
        })
        .collect();

    for (i, &w) in weights.iter().enumerate() {
        let frac = 1.0 - (i as f64) / (rings as f64);
        let expand = spread + blur * frac;
        let ring_path = if expand.abs() > 0.15 {
            offset_vector_path_parallel(&shifted, -expand, 3.0)
        } else {
            shifted.clone()
        };
        let alpha = ((f64::from(spec.color.a) * (w / weight_sum.max(1e-6)))
            .round()
            .clamp(1.0, 255.0)) as u8;
        out.push(PaintCommand::FillPath {
            path: ring_path,
            fill_rule,
            brush: PaintBrush::Solid(spec.color.with_alpha(alpha)),
        });
    }
}

/// Emit clipped inner shadow inside `path` using an `EvenOdd` inverse cutout mask.
pub fn emit_inner_shadow_pro(
    path: &VectorPath,
    fill_rule: FillRule,
    bounds: RectPx,
    spec: &InnerShadowProSpec,
    out: &mut Vec<PaintCommand>,
) {
    if path.is_empty() || spec.color.a == 0 {
        return;
    }
    let dx = sanitize_f64(spec.offset_x, 0.0);
    let dy = sanitize_f64(spec.offset_y, 0.0);
    let blur = sanitize_f64(spec.blur_radius, 0.0).max(0.0);
    let rings = if blur > 0.25 {
        spec.rings.clamp(1, 8)
    } else {
        1
    };

    let pad = (blur + dx.abs() + dy.abs() + 16.0).max(20.0);
    let outer_box = VectorPath::from_rect(
        bounds.x - pad,
        bounds.y - pad,
        bounds.width + 2.0 * pad,
        bounds.height + 2.0 * pad,
    );

    out.push(PaintCommand::PushClip {
        shape: ClipShape::VectorPath {
            path: path.clone(),
            fill_rule,
        },
    });
    for i in 0..rings {
        let t = ((i + 1) as f64) / (rings as f64);
        let inset = blur * (1.0 - t) * 0.55;
        let shifted = path.transform(&Transform2D::translate(dx * t, dy * t));
        let cutout = if inset > 0.15 {
            offset_vector_path_parallel(&shifted, inset, 3.0)
        } else {
            shifted
        };
        // Compound EvenOdd path: outer box minus cutout leaves shadow strictly along inner rim.
        let mut mask = outer_box.clone();
        mask.verbs.extend(cutout.verbs);
        let alpha = ((f64::from(spec.color.a) / (rings as f64) * (0.55 + 0.45 * t))
            .round()
            .clamp(1.0, 255.0)) as u8;
        out.push(PaintCommand::FillPath {
            path: mask,
            fill_rule: FillRule::EvenOdd,
            brush: PaintBrush::Solid(spec.color.with_alpha(alpha)),
        });
    }
    out.push(PaintCommand::PopClip);
}

/// Emit a perspective ground-plane shadow anchored at the shape baseline `bounds.y + bounds.height`.
pub fn emit_perspective_shadow_pro(
    path: &VectorPath,
    fill_rule: FillRule,
    bounds: RectPx,
    spec: &PerspectiveShadowProSpec,
    out: &mut Vec<PaintCommand>,
) {
    if path.is_empty() || spec.color.a == 0 {
        return;
    }
    let anchor_x = bounds.x + bounds.width * 0.5;
    let anchor_y = bounds.y + bounds.height;
    let skew_rad = sanitize_f64(spec.skew_x_deg, -30.0)
        .clamp(-75.0, 75.0)
        .to_radians();
    let sy = sanitize_f64(spec.scale_y, 0.42).clamp(0.08, 1.5);
    let dx = sanitize_f64(spec.offset_x, 0.0);
    let dy = sanitize_f64(spec.offset_y, 0.0);
    let blur = sanitize_f64(spec.blur_radius, 0.0).max(0.0);
    let rings = if blur > 0.25 {
        spec.rings.clamp(1, 8)
    } else {
        1
    };

    let m = Transform2D::translate(anchor_x + dx, anchor_y + dy)
        .compose(&Transform2D::skew(skew_rad, 0.0))
        .compose(&Transform2D::scale(1.0, sy))
        .compose(&Transform2D::translate(-anchor_x, -anchor_y));
    let projected = path.transform(&m);

    for i in 0..rings {
        let frac = 1.0 - (i as f64) / (rings as f64);
        let ring_path = if blur * frac > 0.15 {
            offset_vector_path_parallel(&projected, -blur * frac * 0.6, 3.0)
        } else {
            projected.clone()
        };
        let alpha = ((f64::from(spec.color.a) / (rings as f64) * (0.4 + 0.6 * (1.0 - frac)))
            .round()
            .clamp(1.0, 255.0)) as u8;
        out.push(PaintCommand::FillPath {
            path: ring_path,
            fill_rule,
            brush: PaintBrush::Solid(spec.color.with_alpha(alpha)),
        });
    }
}

// ── Glossy Floor Reflection ──────────────────────────────────────────────────

/// Glossy floor reflection specification (`<a:reflection>`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReflectionProSpec {
    /// Starting reflection opacity at mirror baseline `[0.0, 1.0]` (e.g. `0.50`).
    pub fade_start: f64,
    /// Ending reflection opacity at bottom of reflected strip `[0.0, 1.0]` (e.g. `0.0`).
    pub fade_end: f64,
    /// Soft horizontal blur spread in px.
    pub blur: f64,
    /// Vertical gap in px between shape bottom and reflection top.
    pub distance: f64,
    /// Fraction of shape height to reflect `[0.1, 1.0]`.
    pub size_ratio: f64,
    /// Optional horizontal skew in degrees.
    pub skew_x_deg: f64,
    /// Number of horizontal alpha-fade clip slices (`4..=24`).
    pub slices: usize,
}

impl Default for ReflectionProSpec {
    fn default() -> Self {
        Self {
            fade_start: 0.48,
            fade_end: 0.0,
            blur: 2.0,
            distance: 3.0,
            size_ratio: 0.55,
            skew_x_deg: 0.0,
            slices: 10,
        }
    }
}

/// Build a hierarchical [`LayerNode`] containing the vertically mirrored, progressively faded
/// glossy floor reflection of `path` filled with `base_color`.
pub fn build_reflection_layer(
    path: &VectorPath,
    fill_rule: FillRule,
    bounds: RectPx,
    base_color: PaintColor,
    spec: &ReflectionProSpec,
) -> Option<LayerNode> {
    if path.is_empty() || base_color.a == 0 || bounds.width <= 1e-6 || bounds.height <= 1e-6 {
        return None;
    }
    let fade_start = sanitize_f64(spec.fade_start, 0.48).clamp(0.0, 1.0);
    let fade_end = sanitize_f64(spec.fade_end, 0.0).clamp(0.0, 1.0);
    if fade_start <= 1e-4 && fade_end <= 1e-4 {
        return None;
    }

    let dist = sanitize_f64(spec.distance, 0.0).max(0.0);
    let ratio = sanitize_f64(spec.size_ratio, 0.55).clamp(0.08, 1.0);
    let blur = sanitize_f64(spec.blur, 0.0).clamp(0.0, 24.0);
    let skew_rad = sanitize_f64(spec.skew_x_deg, 0.0)
        .clamp(-60.0, 60.0)
        .to_radians();
    let slices = spec.slices.clamp(3, 24);

    let mirror_top = bounds.y + bounds.height + dist;
    let reflect_h = bounds.height * ratio;
    let slice_h = reflect_h / (slices as f64);

    // Mirror Y around bottom edge + shift down by `dist`.
    let cx = bounds.x + bounds.width * 0.5;
    let mirror_m = Transform2D::translate(cx, mirror_top)
        .compose(&Transform2D::skew(skew_rad, 0.0))
        .compose(&Transform2D::scale(1.0, -1.0))
        .compose(&Transform2D::translate(-cx, -(bounds.y + bounds.height)));
    let mirrored = path.transform(&mirror_m);
    let blurred = if blur > 0.4 {
        offset_vector_path_parallel(&mirrored, -blur * 0.35, 3.0)
    } else {
        mirrored
    };

    let clip_margin = bounds.width * 0.5 + blur + bounds.height * skew_rad.tan().abs() + 8.0;
    let mut children = Vec::with_capacity(slices);

    for i in 0..slices {
        let t = ((i as f64) + 0.5) / (slices as f64);
        let alpha_factor = (fade_start + (fade_end - fade_start) * t).clamp(0.0, 1.0);
        if alpha_factor <= 1e-3 {
            continue;
        }
        let strip = RectPx {
            x: bounds.x - clip_margin,
            y: mirror_top + (i as f64) * slice_h,
            width: bounds.width + 2.0 * clip_margin,
            height: slice_h + 0.35, // subtle overlap avoids hairline seams
        };
        let slice_alpha = ((f64::from(base_color.a) * alpha_factor)
            .round()
            .clamp(1.0, 255.0)) as u8;
        let cmd = PaintCommand::FillPath {
            path: blurred.clone(),
            fill_rule,
            brush: PaintBrush::Solid(base_color.with_alpha(slice_alpha)),
        };
        children.push(LayerNode::Clip {
            shape: ClipShape::Rect(strip),
            child: Box::new(LayerNode::leaf(vec![cmd])),
        });
    }

    if children.is_empty() {
        return None;
    }

    Some(LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some("reflection-pro".to_string()),
            ..GroupMetadata::default()
        }),
        children,
    })
}

// ── Outer Glow & Soft-Edge Alpha Feathering ──────────────────────────────────

/// Outer luminescent halo specification (`<a:glow>`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OuterGlowProSpec {
    pub radius_px: f64,
    pub color: PaintColor,
    pub opacity: f64,
    pub rings: usize,
}

impl Default for OuterGlowProSpec {
    fn default() -> Self {
        Self {
            radius_px: 8.0,
            color: PaintColor::rgb(59, 130, 246),
            opacity: 0.65,
            rings: 6,
        }
    }
}

/// Emit soft concentric outer glow halos behind `path`.
pub fn emit_outer_glow_pro(
    path: &VectorPath,
    fill_rule: FillRule,
    spec: &OuterGlowProSpec,
    out: &mut Vec<PaintCommand>,
) {
    let radius = sanitize_f64(spec.radius_px, 0.0);
    let opacity = sanitize_f64(spec.opacity, 0.0).clamp(0.0, 1.0);
    if path.is_empty() || radius <= 0.25 || opacity <= 1e-4 || spec.color.a == 0 {
        return;
    }
    let rings = spec.rings.clamp(2, 12);
    let base_alpha = (f64::from(spec.color.a) / 255.0) * opacity;

    for i in (1..=rings).rev() {
        let frac = (i as f64) / (rings as f64);
        // Gaussian falloff curve for smooth halo roll-off.
        let falloff = (-2.2 * frac * frac).exp();
        let ring_alpha = ((base_alpha * falloff / (rings as f64) * 2.2) * 255.0)
            .round()
            .clamp(1.0, 255.0) as u8;
        let expanded = offset_vector_path_parallel(path, -(radius * frac), 3.0);
        out.push(PaintCommand::FillPath {
            path: expanded,
            fill_rule,
            brush: PaintBrush::Solid(spec.color.with_alpha(ring_alpha)),
        });
    }
}

/// Soft-edge alpha feathering specification (`<a:softEdge>`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoftEdgeProSpec {
    pub radius_px: f64,
    pub rings: usize,
}

impl Default for SoftEdgeProSpec {
    fn default() -> Self {
        Self {
            radius_px: 6.0,
            rings: 6,
        }
    }
}

/// Emit a soft-edge alpha-feathered fill replacing the hard edge of `path` with concentric
/// inward translucent bands that reach full opacity at depth `radius_px`.
pub fn emit_soft_edge_fill_pro(
    path: &VectorPath,
    fill_rule: FillRule,
    base_color: PaintColor,
    spec: &SoftEdgeProSpec,
    out: &mut Vec<PaintCommand>,
) {
    let radius = sanitize_f64(spec.radius_px, 0.0);
    if path.is_empty() || base_color.a == 0 {
        return;
    }
    if radius <= 0.25 {
        out.push(PaintCommand::FillPath {
            path: path.clone(),
            fill_rule,
            brush: PaintBrush::Solid(base_color),
        });
        return;
    }
    let rings = spec.rings.clamp(2, 12);
    let per_ring = (f64::from(base_color.a) / (rings as f64)).clamp(1.0, 255.0);
    for i in 0..rings {
        let frac = (i as f64) / (rings as f64);
        let inset = radius * frac;
        let ring_path = if inset > 0.15 {
            offset_vector_path_parallel(path, inset, 3.0)
        } else {
            path.clone()
        };
        let alpha = (per_ring * (0.75 + 0.50 * frac)).round().clamp(1.0, 255.0) as u8;
        out.push(PaintCommand::FillPath {
            path: ring_path,
            fill_rule,
            brush: PaintBrush::Solid(base_color.with_alpha(alpha)),
        });
    }
}

// ── 3D Extrusion + Top/Bottom Bevel Composer ─────────────────────────────────

/// Complete 3D shape extrusion, bevel, camera, and lighting specification (`<a:sp3d>` + `<a:scene3d>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shape3DProSpec {
    pub camera: Camera3DSpec,
    pub light_rig: LightRig3D,
    pub material: SurfaceMaterial3D,
    /// Extrusion thickness along `-Z` in px (`0.0` = bevel-only without side wall extrusion).
    pub extrusion_depth_px: f64,
    /// Optional custom extrusion wall color (defaults to darkened shape fill color).
    pub extrusion_color: Option<PaintColor>,
    /// Optional top bevel profile & dimensions.
    pub top_bevel: Option<BevelSurfaceSpec>,
    /// Optional bottom bevel profile & dimensions.
    pub bottom_bevel: Option<BevelSurfaceSpec>,
    /// Number of bevel shading rings per bevel face (`2..=8`).
    pub bevel_steps: usize,
}

impl Default for Shape3DProSpec {
    fn default() -> Self {
        Self {
            camera: Camera3DSpec::from_preset(CameraPreset::PerspectiveRelaxed),
            light_rig: LightRig3D::from_kind(LightRigKind::ThreePt),
            material: SurfaceMaterial3D::plastic(),
            extrusion_depth_px: 12.0,
            extrusion_color: None,
            top_bevel: Some(BevelSurfaceSpec::default()),
            bottom_bevel: None,
            bevel_steps: 4,
        }
    }
}

/// Emit back-to-front painter-sorted 3D extruded wall facets (and optional bottom bevel)
/// behind the shape's front face.
pub fn emit_3d_extrusion_behind(
    path: &VectorPath,
    bounds: RectPx,
    base_color: PaintColor,
    spec: &Shape3DProSpec,
    out: &mut Vec<PaintCommand>,
) {
    let depth = sanitize_f64(spec.extrusion_depth_px, 0.0).max(0.0);
    if path.is_empty() || depth <= 0.25 {
        return;
    }

    let pivot = Vec3::new(
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
        0.0,
    );
    let wall_base = spec
        .extrusion_color
        .unwrap_or_else(|| base_color.darken(0.18));
    let rot = spec.camera.rotation_matrix();
    let view_dir = Vec3::UNIT_Z;

    // Project back cap (if bottom bevel exists, emit a bottom shaded ring on the back face).
    let back_path = project_path_3d(path, pivot, -depth, &spec.camera);
    if let Some(bot_bevel) = spec.bottom_bevel {
        let bot_normal = rot.transform_dir(compute_bevel_normal(0.0, 1.0, 0.5, bot_bevel, true));
        let bot_color = shade_surface_3d(
            wall_base,
            bot_normal,
            view_dir,
            &spec.light_rig,
            &spec.material,
        );
        out.push(PaintCommand::FillPath {
            path: back_path,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(bot_color),
        });
    }

    // Build side wall quads from flattened perimeter contours, sorted back-to-front by average Z.
    let contours = path.flatten(1.2);
    let mut quads: Vec<(f64, VectorPath, PaintColor)> = Vec::new();

    for contour in contours {
        if contour.len() < 2 {
            continue;
        }
        // Compute signed area to orient outward edge normals consistently.
        let mut area2 = 0.0;
        for w in contour.windows(2) {
            area2 += w[0].0 * w[1].1 - w[1].0 * w[0].1;
        }
        let winding_sign = if area2 >= 0.0 { 1.0 } else { -1.0 };

        for w in contour.windows(2) {
            let a = w[0];
            let b = w[1];
            let dx = b.0 - a.0;
            let dy = b.1 - a.1;
            let seg_len = dx.hypot(dy);
            if seg_len <= 1e-4 {
                continue;
            }
            let outward_local = Vec3::new(
                winding_sign * dy / seg_len,
                -winding_sign * dx / seg_len,
                0.0,
            );
            let world_normal = rot.transform_dir(outward_local).normalize();

            let f0 = project_point_3d(Vec3::new(a.0, a.1, 0.0), pivot, &spec.camera);
            let f1 = project_point_3d(Vec3::new(b.0, b.1, 0.0), pivot, &spec.camera);
            let b1 = project_point_3d(Vec3::new(b.0, b.1, -depth), pivot, &spec.camera);
            let b0 = project_point_3d(Vec3::new(a.0, a.1, -depth), pivot, &spec.camera);

            let avg_z = 0.25 * (f0.depth_z + f1.depth_z + b1.depth_z + b0.depth_z);
            let shaded = shade_surface_3d(
                wall_base,
                world_normal,
                view_dir,
                &spec.light_rig,
                &spec.material,
            );
            let quad = VectorPath::from_polygon(
                &[(f0.x, f0.y), (f1.x, f1.y), (b1.x, b1.y), (b0.x, b0.y)],
                true,
            );
            quads.push((avg_z, quad, shaded));
        }
    }

    // Painter's algorithm: draw farthest (smallest depth_z) facets first.
    quads.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, quad, color) in quads {
        out.push(PaintCommand::FillPath {
            path: quad,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(color),
        });
    }
}

/// Emit shaded top bevel rim rings directly over the front face of `path`, using the
/// selected 12-profile [`BevelProfileKind`] and [`LightRig3D`] Blinn-Phong illumination.
pub fn emit_3d_top_bevel_overlay(
    path: &VectorPath,
    bounds: RectPx,
    base_color: PaintColor,
    spec: &Shape3DProSpec,
    out: &mut Vec<PaintCommand>,
) {
    let Some(bevel) = spec.top_bevel else {
        return;
    };
    if path.is_empty() || bevel.width_px <= 0.25 || bevel.height_px <= 0.05 || base_color.a == 0 {
        return;
    }

    let steps = spec.bevel_steps.clamp(2, 8);
    let pivot = Vec3::new(
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
        0.0,
    );
    let rot = spec.camera.rotation_matrix();
    let view_dir = Vec3::UNIT_Z;
    let contours = path.flatten(1.5);
    let ring_w = (bevel.width_px / (steps as f64)).max(0.5);

    // Emit shaded bevel segments around the perimeter for each radial step from outer edge inward.
    for step in 0..steps {
        let t = ((step as f64) + 0.5) / (steps as f64);
        let inset = bevel.width_px * t;
        let h_z = bevel.profile.height_at(t) * bevel.height_px;

        for contour in &contours {
            if contour.len() < 2 {
                continue;
            }
            let mut area2 = 0.0;
            for w in contour.windows(2) {
                area2 += w[0].0 * w[1].1 - w[1].0 * w[0].1;
            }
            let winding_sign = if area2 >= 0.0 { 1.0 } else { -1.0 };

            let ring_path = VectorPath::from_polygon(contour, true);
            let inset_path = offset_vector_path_parallel(&ring_path, inset, 3.0);
            let inset_contours = inset_path.flatten(1.5);
            let Some(pts) = inset_contours.first() else {
                continue;
            };
            if pts.len() < 2 {
                continue;
            }

            // Sample directional shading per edge segment so top-left catches highlight and
            // bottom-right catches shadow under ThreePt / Morning / Harsh rigs.
            for w in pts.windows(2) {
                let dx = w[1].0 - w[0].0;
                let dy = w[1].1 - w[0].1;
                let len = dx.hypot(dy);
                if len <= 1e-4 {
                    continue;
                }
                let enx = winding_sign * dy / len;
                let eny = -winding_sign * dx / len;
                let local_n = compute_bevel_normal(enx, eny, t, bevel, false);
                let world_n = rot.transform_dir(local_n).normalize();
                let shaded = shade_surface_3d(
                    base_color,
                    world_n,
                    view_dir,
                    &spec.light_rig,
                    &spec.material,
                );
                let p0 = project_point_3d(Vec3::new(w[0].0, w[0].1, h_z), pivot, &spec.camera);
                let p1 = project_point_3d(Vec3::new(w[1].0, w[1].1, h_z), pivot, &spec.camera);
                let mut seg = VectorPath::with_capacity(2);
                seg.move_to(p0.x, p0.y).line_to(p1.x, p1.y);
                out.push(PaintCommand::StrokePath {
                    path: seg,
                    stroke: StrokeStyle {
                        width: ring_w * 1.15,
                        dash_array: Vec::new(),
                        dash_offset: 0.0,
                        cap: crate::paint::LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    color: shaded,
                });
            }
        }
    }
}
