//! Core document measurement units ([`HwpUnit`], [`Margins`], [`RectPx`]) and color primitives ([`ColorRef`]).
//!
//! # Example
//! ```
//! use hwp2x::{ColorRef, HwpUnit};
//!
//! let size = HwpUnit::from_pt(12.0);
//! assert_eq!(size.raw(), 1200);
//! assert_eq!(size.to_string(), "12.00pt");
//!
//! let blue = ColorRef::from_hex("#1D4ED8").unwrap();
//! assert_eq!(blue.to_string(), "#1D4ED8");
//! ```

use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Add, Neg, Sub};

/// Hancom document unit: 1 inch = 7,200 HWPUNIT = 25.4 mm = 72 pt = 96 CSS px.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct HwpUnit(pub i32);

impl HwpUnit {
    pub const ZERO: Self = Self(0);
    pub const PER_INCH: f64 = 7200.0;
    pub const PER_PT: f64 = 100.0;
    pub const PER_MM: f64 = 7200.0 / 25.4;
    pub const PER_PX: f64 = 75.0; // 7200 / 96

    /// Standard A4 width (210 mm = 59,528 HWPUNIT).
    pub const A4_WIDTH: Self = Self(59_528);
    /// Standard A4 height (297 mm = 84,188 HWPUNIT).
    pub const A4_HEIGHT: Self = Self(84_188);

    #[inline]
    pub const fn new(raw: i32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> i32 {
        self.0
    }

    #[inline]
    pub fn from_pt(pt: f64) -> Self {
        Self((pt * Self::PER_PT).round() as i32)
    }

    #[inline]
    pub fn to_pt(self) -> f64 {
        f64::from(self.0) / Self::PER_PT
    }

    #[inline]
    pub fn from_mm(mm: f64) -> Self {
        Self((mm * Self::PER_MM).round() as i32)
    }

    #[inline]
    pub fn to_mm(self) -> f64 {
        f64::from(self.0) / Self::PER_MM
    }

    #[inline]
    pub fn from_px(px: f64) -> Self {
        Self((px * Self::PER_PX).round() as i32)
    }

    #[inline]
    pub fn to_px(self) -> f64 {
        f64::from(self.0) / Self::PER_PX
    }

    #[inline]
    pub fn from_inches(inches: f64) -> Self {
        Self((inches * Self::PER_INCH).round() as i32)
    }

    #[inline]
    pub fn to_inches(self) -> f64 {
        f64::from(self.0) / Self::PER_INCH
    }

    #[inline]
    pub fn max(self, other: Self) -> Self {
        Self(self.0.max(other.0))
    }

    #[inline]
    pub fn min(self, other: Self) -> Self {
        Self(self.0.min(other.0))
    }
}

impl Add for HwpUnit {
    type Output = Self;
    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_add(rhs.0))
    }
}

impl Sub for HwpUnit {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl Neg for HwpUnit {
    type Output = Self;
    fn neg(self) -> Self::Output {
        Self(self.0.saturating_neg())
    }
}

impl fmt::Display for HwpUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2}pt", self.to_pt())
    }
}

/// RGB color stored cleanly while supporting Windows/HWP `0x00BBGGRR` COLORREF encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ColorRef {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl ColorRef {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
    };
    pub const TRANSPARENT_SENTINEL: u32 = 0xFFFF_FFFF;

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Decode HWP / Windows COLORREF (`0x00BBGGRR`).
    pub const fn from_hwp_bgr(raw: u32) -> Self {
        Self {
            r: (raw & 0xFF) as u8,
            g: ((raw >> 8) & 0xFF) as u8,
            b: ((raw >> 16) & 0xFF) as u8,
        }
    }

    /// Encode to HWP / Windows COLORREF (`0x00BBGGRR`).
    pub const fn to_hwp_bgr(self) -> u32 {
        (self.r as u32) | ((self.g as u32) << 8) | ((self.b as u32) << 16)
    }

    /// Parse CSS hex `#RRGGBB` or `RRGGBB`.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.trim().trim_start_matches('#');
        if s.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    pub fn to_css_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn to_pdf_rgb(self) -> (f64, f64, f64) {
        (
            f64::from(self.r) / 255.0,
            f64::from(self.g) / 255.0,
            f64::from(self.b) / 255.0,
        )
    }
}

impl fmt::Display for ColorRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Margins {
    pub left: HwpUnit,
    pub right: HwpUnit,
    pub top: HwpUnit,
    pub bottom: HwpUnit,
}

impl Margins {
    pub const fn uniform(v: HwpUnit) -> Self {
        Self {
            left: v,
            right: v,
            top: v,
            bottom: v,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RectPx {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
