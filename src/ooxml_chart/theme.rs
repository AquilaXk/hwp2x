//! Office & Hancom DrawingML theme color resolver and HSL/RGB color transform engine.
//!
//! Resolves `a:srgbClr`, `a:sysClr`, and `a:schemeClr` (`accent1..6`, `dk1`/`lt1`/`dk2`/`lt2`,
//! `tx1`/`bg1`/`tx2`/`bg2`, `hlink`, `folHlink`) and applies ECMA-376 DrawingML color
//! modifiers (`lumMod`, `lumOff`, `tint`, `shade`, `satMod`, `satOff`, `alpha`).

use crate::ooxml_chart::types::{
    ChartModel, ColorSource, ColorSpec, ColorTransform, FillStyle, LineStyle, ShapeStyle,
};
use crate::units::ColorRef;

/// Office / Hancom DrawingML theme color palette.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartTheme {
    pub dk1: ColorRef,
    pub lt1: ColorRef,
    pub dk2: ColorRef,
    pub lt2: ColorRef,
    pub accents: [ColorRef; 6],
    pub hlink: ColorRef,
    pub fol_hlink: ColorRef,
    /// Extended cycle when a chart has more than 6 series.
    pub extra_cycle: Vec<ColorRef>,
}

impl Default for ChartTheme {
    fn default() -> Self {
        Self::office_default()
    }
}

impl ChartTheme {
    /// Standard Office 2013+/2016+ DrawingML theme palette.
    pub fn office_default() -> Self {
        Self {
            dk1: ColorRef::rgb(0x00, 0x00, 0x00),
            lt1: ColorRef::rgb(0xFF, 0xFF, 0xFF),
            dk2: ColorRef::rgb(0x44, 0x54, 0x6A),
            lt2: ColorRef::rgb(0xE7, 0xE6, 0xE6),
            accents: [
                ColorRef::rgb(0x44, 0x72, 0xC4), // accent1: Blue
                ColorRef::rgb(0xED, 0x7D, 0x31), // accent2: Orange
                ColorRef::rgb(0xA5, 0xA5, 0xA5), // accent3: Gray
                ColorRef::rgb(0xFF, 0xC0, 0x00), // accent4: Gold
                ColorRef::rgb(0x5B, 0x9B, 0xD5), // accent5: Sky Blue
                ColorRef::rgb(0x70, 0xAD, 0x47), // accent6: Green
            ],
            hlink: ColorRef::rgb(0x05, 0x63, 0xC1),
            fol_hlink: ColorRef::rgb(0x95, 0x4F, 0x72),
            extra_cycle: vec![
                ColorRef::rgb(0x26, 0x44, 0x78),
                ColorRef::rgb(0x9E, 0x48, 0x0E),
                ColorRef::rgb(0x63, 0x63, 0x63),
                ColorRef::rgb(0x99, 0x73, 0x00),
                ColorRef::rgb(0x25, 0x5E, 0x91),
                ColorRef::rgb(0x43, 0x68, 0x2B),
            ],
        }
    }

    /// Hancom Office (`ho:hncChartStyle/@colorIndex`) built-in chart palettes.
    pub fn hancom_palette(color_index: u32) -> Self {
        match color_index {
            // Color index 0: Classic Hancom / Office vivid palette
            0 => Self::office_default(),
            // Color index 1: Cool Blue-Teal-Green
            1 => Self {
                accents: [
                    ColorRef::rgb(0x25, 0x63, 0xEB),
                    ColorRef::rgb(0x0D, 0x94, 0x88),
                    ColorRef::rgb(0x16, 0xA3, 0x4A),
                    ColorRef::rgb(0x02, 0x84, 0xC7),
                    ColorRef::rgb(0x4F, 0x46, 0xE5),
                    ColorRef::rgb(0x08, 0x91, 0xB2),
                ],
                ..Self::office_default()
            },
            // Color index 2: Warm Sunset
            2 => Self {
                accents: [
                    ColorRef::rgb(0xEA, 0x58, 0x0C),
                    ColorRef::rgb(0xDC, 0x26, 0x26),
                    ColorRef::rgb(0xCA, 0x8A, 0x04),
                    ColorRef::rgb(0xDB, 0x27, 0x77),
                    ColorRef::rgb(0x93, 0x33, 0xEA),
                    ColorRef::rgb(0xD9, 0x77, 0x06),
                ],
                ..Self::office_default()
            },
            // Color index 3: Monochrome Blue shades
            3 => Self {
                accents: [
                    ColorRef::rgb(0x1E, 0x3A, 0x8A),
                    ColorRef::rgb(0x1D, 0x4E, 0xD8),
                    ColorRef::rgb(0x3B, 0x82, 0xF6),
                    ColorRef::rgb(0x60, 0xA5, 0xFA),
                    ColorRef::rgb(0x93, 0xC5, 0xFD),
                    ColorRef::rgb(0xBF, 0xDB, 0xFE),
                ],
                ..Self::office_default()
            },
            // Color index 4: Monochrome Green shades
            4 => Self {
                accents: [
                    ColorRef::rgb(0x14, 0x53, 0x2D),
                    ColorRef::rgb(0x15, 0x80, 0x3D),
                    ColorRef::rgb(0x22, 0xC5, 0x5E),
                    ColorRef::rgb(0x4A, 0xDE, 0x80),
                    ColorRef::rgb(0x86, 0xEF, 0xAC),
                    ColorRef::rgb(0xBB, 0xF7, 0xD0),
                ],
                ..Self::office_default()
            },
            _ => Self::office_default(),
        }
    }

    /// Select the appropriate theme for a parsed [`ChartModel`].
    pub fn for_model(model: &ChartModel) -> Self {
        if let Some(idx) = model.hancom_color_index {
            Self::hancom_palette(idx)
        } else {
            Self::office_default()
        }
    }

    /// Default series/slice color by 0-based index, cycling accents and shaded variants.
    pub fn series_color(&self, index: usize) -> ColorRef {
        if index < 6 {
            self.accents[index]
        } else if !self.extra_cycle.is_empty() && index < 6 + self.extra_cycle.len() {
            self.extra_cycle[index - 6]
        } else {
            let base = self.accents[index % 6];
            let cycle = (index / 6) % 3;
            match cycle {
                1 => shade_color(base, 0.72),
                2 => tint_color(base, 0.65),
                _ => base,
            }
        }
    }

    /// Resolve a DrawingML `schemeClr` name into its base RGB color.
    pub fn resolve_scheme(&self, name: &str) -> ColorRef {
        match name.trim() {
            "dk1" | "tx1" => self.dk1,
            "lt1" | "bg1" => self.lt1,
            "dk2" | "tx2" => self.dk2,
            "lt2" | "bg2" => self.lt2,
            "accent1" => self.accents[0],
            "accent2" => self.accents[1],
            "accent3" => self.accents[2],
            "accent4" => self.accents[3],
            "accent5" => self.accents[4],
            "accent6" => self.accents[5],
            "hlink" => self.hlink,
            "folHlink" => self.fol_hlink,
            "phClr" => self.accents[0],
            _ => self.dk1,
        }
    }

    /// Resolve a Windows `sysClr` value when `lastClr` is omitted.
    pub fn resolve_sys_color(val: &str, last_clr: Option<ColorRef>) -> ColorRef {
        if let Some(c) = last_clr {
            return c;
        }
        match val {
            "window" | "highlightText" | "btnHighlight" => ColorRef::WHITE,
            "windowText" | "btnText" | "captionText" | "infoText" => ColorRef::BLACK,
            "windowFrame" | "grayText" => ColorRef::rgb(128, 128, 128),
            "highlight" => ColorRef::rgb(0, 120, 215),
            "btnFace" => ColorRef::rgb(240, 240, 240),
            "btnShadow" => ColorRef::rgb(160, 160, 160),
            _ => ColorRef::BLACK,
        }
    }

    /// Resolve a [`ColorSpec`] into `(ColorRef, alpha)` where `alpha` is in `0.0..=1.0`.
    pub fn resolve_color_rgba(&self, spec: &ColorSpec) -> (ColorRef, f64) {
        let base = match &spec.source {
            ColorSource::Srgb(c) => *c,
            ColorSource::Scheme(name) => self.resolve_scheme(name),
            ColorSource::System { val, last_clr } => Self::resolve_sys_color(val, *last_clr),
        };
        apply_color_transforms(base, &spec.transforms)
    }

    /// Resolve a [`ColorSpec`] into an opaque RGB [`ColorRef`] (compositing alpha over white).
    pub fn resolve_color(&self, spec: &ColorSpec) -> ColorRef {
        let (rgb, alpha) = self.resolve_color_rgba(spec);
        if alpha >= 0.999 {
            rgb
        } else {
            blend_over(rgb, ColorRef::WHITE, alpha)
        }
    }

    /// Resolve a primary representative color from a [`FillStyle`] (None for `NoFill`).
    pub fn resolve_fill_color(&self, fill: &FillStyle) -> Option<ColorRef> {
        match fill {
            FillStyle::NoFill => None,
            FillStyle::Solid(c) => Some(self.resolve_color(c)),
            FillStyle::Gradient { stops, .. } => stops.first().map(|(_, c)| self.resolve_color(c)),
            FillStyle::Pattern { fg, bg, .. } => {
                fg.as_ref().or(bg.as_ref()).map(|c| self.resolve_color(c))
            }
        }
    }

    /// Resolve a representative fill color from a [`ShapeStyle`].
    pub fn resolve_shape_fill_color(&self, style: &ShapeStyle) -> Option<ColorRef> {
        style.fill.as_ref().and_then(|f| self.resolve_fill_color(f))
    }

    /// Resolve a stroke color from a [`LineStyle`] (returns `None` when `no_fill` is true).
    pub fn resolve_line_color(&self, line: &LineStyle) -> Option<ColorRef> {
        if line.no_fill {
            return None;
        }
        line.fill.as_ref().and_then(|f| self.resolve_fill_color(f))
    }
}

/// Apply ECMA-376 DrawingML color transforms (`lumMod`, `lumOff`, `tint`, `shade`, `satMod`,
/// `satOff`, `alpha`) in their declared sequence.
pub fn apply_color_transforms(base: ColorRef, transforms: &[ColorTransform]) -> (ColorRef, f64) {
    let mut r = f64::from(base.r) / 255.0;
    let mut g = f64::from(base.g) / 255.0;
    let mut b = f64::from(base.b) / 255.0;
    let mut alpha = 1.0f64;

    for &tr in transforms {
        match tr {
            ColorTransform::LumMod(m) => {
                let (h, s, l) = rgb_to_hsl(r, g, b);
                let l2 = (l * m).clamp(0.0, 1.0);
                (r, g, b) = hsl_to_rgb(h, s, l2);
            }
            ColorTransform::LumOff(o) => {
                let (h, s, l) = rgb_to_hsl(r, g, b);
                let l2 = (l + o).clamp(0.0, 1.0);
                (r, g, b) = hsl_to_rgb(h, s, l2);
            }
            ColorTransform::SatMod(m) => {
                let (h, s, l) = rgb_to_hsl(r, g, b);
                let s2 = (s * m).clamp(0.0, 1.0);
                (r, g, b) = hsl_to_rgb(h, s2, l);
            }
            ColorTransform::SatOff(o) => {
                let (h, s, l) = rgb_to_hsl(r, g, b);
                let s2 = (s + o).clamp(0.0, 1.0);
                (r, g, b) = hsl_to_rgb(h, s2, l);
            }
            ColorTransform::Tint(t) => {
                // OOXML tint: c' = c * t + (1 - t)
                let t = t.clamp(0.0, 1.0);
                r = (r * t + (1.0 - t)).clamp(0.0, 1.0);
                g = (g * t + (1.0 - t)).clamp(0.0, 1.0);
                b = (b * t + (1.0 - t)).clamp(0.0, 1.0);
            }
            ColorTransform::Shade(s) => {
                // OOXML shade: c' = c * s
                let s = s.clamp(0.0, 1.0);
                r = (r * s).clamp(0.0, 1.0);
                g = (g * s).clamp(0.0, 1.0);
                b = (b * s).clamp(0.0, 1.0);
            }
            ColorTransform::Alpha(a) => {
                alpha = a.clamp(0.0, 1.0);
            }
        }
    }

    let out = ColorRef::rgb(
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    );
    (out, alpha)
}

/// Convert normalized RGB `[0, 1]` to HSL `(h in [0, 1], s in [0, 1], l in [0, 1])`.
pub fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d.abs() < 1e-12 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() < 1e-12 {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if (max - g).abs() < 1e-12 {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

/// Convert HSL `(h in [0, 1], s in [0, 1], l in [0, 1])` to normalized RGB `[0, 1]`.
pub fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    if s.abs() < 1e-12 {
        return (l, l, l);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |mut t: f64| -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (
        hue_to_rgb(h + 1.0 / 3.0),
        hue_to_rgb(h),
        hue_to_rgb(h - 1.0 / 3.0),
    )
}

/// Darken an RGB color toward black by factor `factor` in `0..=1` (e.g. `0.75` = 25% darker).
pub fn shade_color(c: ColorRef, factor: f64) -> ColorRef {
    let f = factor.clamp(0.0, 1.0);
    ColorRef::rgb(
        (f64::from(c.r) * f).round().clamp(0.0, 255.0) as u8,
        (f64::from(c.g) * f).round().clamp(0.0, 255.0) as u8,
        (f64::from(c.b) * f).round().clamp(0.0, 255.0) as u8,
    )
}

/// Lighten an RGB color toward white (`factor = 0.75` means 25% toward white).
pub fn tint_color(c: ColorRef, factor: f64) -> ColorRef {
    let f = factor.clamp(0.0, 1.0);
    let mix = |ch: u8| {
        (f64::from(ch) * f + 255.0 * (1.0 - f))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    ColorRef::rgb(mix(c.r), mix(c.g), mix(c.b))
}

/// Blend `fg` over `bg` with opacity `alpha` in `0.0..=1.0`.
pub fn blend_over(fg: ColorRef, bg: ColorRef, alpha: f64) -> ColorRef {
    let a = alpha.clamp(0.0, 1.0);
    let mix = |f: u8, b: u8| {
        (f64::from(f) * a + f64::from(b) * (1.0 - a))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    ColorRef::rgb(mix(fg.r, bg.r), mix(fg.g, bg.g), mix(fg.b, bg.b))
}
