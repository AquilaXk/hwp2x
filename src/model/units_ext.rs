//! Complete physical & typographic unit conversion matrix (Wave 13).
//!
//! Provides lossless fixed-point and strongly-typed conversions across every unit
//! encountered in Hancom HWP 3.x / HWP 5.0 / HWPX, OOXML, PDF, CSS, European
//! typography, and CJK phototypesetting:
//! - [`HwpUnit`] (`1/7200 in`)
//! - [`Hwp5LegacyUnit`] (`1/14400 in`, 2× HWPUNIT fine grid used in HWP5 paragraph records)
//! - [`Hwp3Unit`] (`1/1800 in`, 4 HWPUNIT)
//! - [`Twip`] (`1/1440 in`, 5 HWPUNIT — RTF / DOC / legacy Windows)
//! - [`Emu`] (`1/914400 in`, 127 EMU = 1 HWPUNIT — OOXML DrawingML / WordprocessingML)
//! - [`Pt`] (`1/72 in`, 100 HWPUNIT — DTP / PostScript / PDF point)
//! - [`Mm`] (`1/25.4 in`), [`Cm`] (`10 mm`), [`Inch`]
//! - [`Px`] (arbitrary DPI, with 96 DPI CSS & 300/600 DPI print constructors)
//! - [`Didot`] (`1238/1157 pt`), [`Cicero`] (`12 Didot`)
//! - [`Q`] (`0.25 mm` CJK phototypesetting *Kyu* / 급 / 級 unit)
//!
//! All rational units share the exact fixed-point hub [`FixedLength`] at
//! `1 / 1_828_800 inch` (`0.5 EMU`), making conversions among `Inch`, `Cm`, `Mm`,
//! `Q`, `Pt`, `Twip`, `Hwp3Unit`, `HwpUnit`, `Hwp5LegacyUnit`, `Emu`, and standard
//! DPIs (`72`, `96`, `150`, `300`, `600`) completely exact with integer arithmetic.

use crate::model::section::PageDef;
use crate::units::{HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Sub};

/// Exact fixed-point physical length in ticks of `1 / 1_828_800 inch` (`0.5 EMU`).
///
/// Every standard document and metric unit is an exact integer multiple of one tick:
/// - `1 Emu`            = `2` ticks
/// - `1 Hwp5LegacyUnit` = `127` ticks
/// - `1 HwpUnit`        = `254` ticks
/// - `1 Hwp3Unit`       = `1_016` ticks
/// - `1 Twip`           = `1_270` ticks
/// - `1 Q (0.25 mm)`    = `18_000` ticks
/// - `1 CSS Px (96dpi)` = `19_050` ticks
/// - `1 Pt`             = `25_400` ticks
/// - `1 Mm`             = `72_000` ticks
/// - `1 Cm`             = `720_000` ticks
/// - `1 Inch`           = `1_828_800` ticks
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct FixedLength(pub i64);

impl FixedLength {
    pub const ZERO: Self = Self(0);

    pub const TICKS_PER_EMU: i64 = 2;
    pub const TICKS_PER_HWP5_LEGACY: i64 = 127;
    pub const TICKS_PER_HWP_UNIT: i64 = 254;
    pub const TICKS_PER_HWP3_UNIT: i64 = 1_016;
    pub const TICKS_PER_TWIP: i64 = 1_270;
    pub const TICKS_PER_Q: i64 = 18_000;
    pub const TICKS_PER_CSS_PX: i64 = 19_050;
    pub const TICKS_PER_PT: i64 = 25_400;
    pub const TICKS_PER_MM: i64 = 72_000;
    pub const TICKS_PER_CM: i64 = 720_000;
    pub const TICKS_PER_INCH: i64 = 1_828_800;

    /// DIN 16507 / TeX Didot point in DTP PostScript points (`1238/1157 TeX pt = 0.376065 mm`).
    pub const DIDOT_IN_PT: f64 = (1238.0 / 1157.0) * (72.0 / 72.27);
    /// One Cicero equals exactly 12 Didot points (`4.512780 mm`).
    pub const DIDOT_PER_CICERO: f64 = 12.0;

    #[inline]
    pub const fn from_ticks(ticks: i64) -> Self {
        Self(ticks)
    }

    #[inline]
    pub const fn ticks(self) -> i64 {
        self.0
    }

    #[inline]
    pub const fn from_hwp_unit(u: HwpUnit) -> Self {
        Self((u.0 as i64).saturating_mul(Self::TICKS_PER_HWP_UNIT))
    }

    #[inline]
    pub const fn from_hwp5_legacy(u: Hwp5LegacyUnit) -> Self {
        Self((u.0 as i64).saturating_mul(Self::TICKS_PER_HWP5_LEGACY))
    }

    #[inline]
    pub const fn from_hwp3_unit(u: Hwp3Unit) -> Self {
        Self((u.0 as i64).saturating_mul(Self::TICKS_PER_HWP3_UNIT))
    }

    #[inline]
    pub const fn from_twip(t: Twip) -> Self {
        Self((t.0 as i64).saturating_mul(Self::TICKS_PER_TWIP))
    }

    #[inline]
    pub const fn from_emu(e: Emu) -> Self {
        Self(e.0.saturating_mul(Self::TICKS_PER_EMU))
    }

    #[inline]
    pub fn from_pt(pt: Pt) -> Self {
        Self((pt.0 * Self::TICKS_PER_PT as f64).round() as i64)
    }

    #[inline]
    pub fn from_mm(mm: Mm) -> Self {
        Self((mm.0 * Self::TICKS_PER_MM as f64).round() as i64)
    }

    #[inline]
    pub fn from_cm(cm: Cm) -> Self {
        Self((cm.0 * Self::TICKS_PER_CM as f64).round() as i64)
    }

    #[inline]
    pub fn from_inch(inch: Inch) -> Self {
        Self((inch.0 * Self::TICKS_PER_INCH as f64).round() as i64)
    }

    #[inline]
    pub fn from_px(px: Px) -> Self {
        let dpi = if px.dpi > 0.0 { px.dpi } else { 96.0 };
        Self(((px.value / dpi) * Self::TICKS_PER_INCH as f64).round() as i64)
    }

    #[inline]
    pub fn from_didot(dd: Didot) -> Self {
        Self::from_pt(Pt(dd.0 * Self::DIDOT_IN_PT))
    }

    #[inline]
    pub fn from_cicero(cc: Cicero) -> Self {
        Self::from_didot(Didot(cc.0 * Self::DIDOT_PER_CICERO))
    }

    #[inline]
    pub fn from_q(q: Q) -> Self {
        Self((q.0 * Self::TICKS_PER_Q as f64).round() as i64)
    }

    /// Rounded division helper (half away from zero) for exact signed integer conversion.
    #[inline]
    const fn div_round(num: i64, den: i64) -> i64 {
        let half = den / 2;
        if num >= 0 {
            num.saturating_add(half) / den
        } else {
            num.saturating_sub(half) / den
        }
    }

    #[inline]
    pub const fn to_hwp_unit(self) -> HwpUnit {
        let v = Self::div_round(self.0, Self::TICKS_PER_HWP_UNIT);
        HwpUnit(clamp_i64_to_i32(v))
    }

    #[inline]
    pub const fn to_hwp5_legacy(self) -> Hwp5LegacyUnit {
        let v = Self::div_round(self.0, Self::TICKS_PER_HWP5_LEGACY);
        Hwp5LegacyUnit(clamp_i64_to_i32(v))
    }

    #[inline]
    pub const fn to_hwp3_unit(self) -> Hwp3Unit {
        let v = Self::div_round(self.0, Self::TICKS_PER_HWP3_UNIT);
        Hwp3Unit(clamp_i64_to_i32(v))
    }

    #[inline]
    pub const fn to_twip(self) -> Twip {
        let v = Self::div_round(self.0, Self::TICKS_PER_TWIP);
        Twip(clamp_i64_to_i32(v))
    }

    #[inline]
    pub const fn to_emu(self) -> Emu {
        Emu(Self::div_round(self.0, Self::TICKS_PER_EMU))
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        Pt(self.0 as f64 / Self::TICKS_PER_PT as f64)
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        Mm(self.0 as f64 / Self::TICKS_PER_MM as f64)
    }

    #[inline]
    pub fn to_cm(self) -> Cm {
        Cm(self.0 as f64 / Self::TICKS_PER_CM as f64)
    }

    #[inline]
    pub fn to_inch(self) -> Inch {
        Inch(self.0 as f64 / Self::TICKS_PER_INCH as f64)
    }

    #[inline]
    pub fn to_px(self, dpi: f64) -> Px {
        let effective_dpi = if dpi > 0.0 { dpi } else { 96.0 };
        Px::new(
            (self.0 as f64 / Self::TICKS_PER_INCH as f64) * effective_dpi,
            effective_dpi,
        )
    }

    #[inline]
    pub fn to_didot(self) -> Didot {
        Didot(self.to_pt().0 / Self::DIDOT_IN_PT)
    }

    #[inline]
    pub fn to_cicero(self) -> Cicero {
        Cicero(self.to_didot().0 / Self::DIDOT_PER_CICERO)
    }

    #[inline]
    pub fn to_q(self) -> Q {
        Q(self.0 as f64 / Self::TICKS_PER_Q as f64)
    }

    /// Returns `true` if converting to `HwpUnit` incurs zero rounding loss.
    #[inline]
    pub const fn is_exact_hwp_unit(self) -> bool {
        self.0 % Self::TICKS_PER_HWP_UNIT == 0
    }

    /// Returns `true` if converting to `Emu` incurs zero rounding loss.
    #[inline]
    pub const fn is_exact_emu(self) -> bool {
        self.0 % Self::TICKS_PER_EMU == 0
    }
}

#[inline]
const fn clamp_i64_to_i32(v: i64) -> i32 {
    if v > i32::MAX as i64 {
        i32::MAX
    } else if v < i32::MIN as i64 {
        i32::MIN
    } else {
        v as i32
    }
}

impl Add for FixedLength {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_add(rhs.0))
    }
}

impl Sub for FixedLength {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl Neg for FixedLength {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self::Output {
        Self(self.0.saturating_neg())
    }
}

impl Mul<i64> for FixedLength {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: i64) -> Self::Output {
        Self(self.0.saturating_mul(rhs))
    }
}

impl Div<i64> for FixedLength {
    type Output = Self;
    #[inline]
    fn div(self, rhs: i64) -> Self::Output {
        Self(self.0 / rhs)
    }
}

// ── Strongly-Typed Physical & Typographic Unit Newtypes ─────────────────────

/// HWP 5.0 legacy fine unit (`1/14400 inch` = `0.5 HWPUNIT`).
///
/// Used inside HWP 5.0 `PARA_SHAPE` margin/indent/line-spacing fields where
/// values are stored at 2× HWPUNIT resolution.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Hwp5LegacyUnit(pub i32);

impl Hwp5LegacyUnit {
    pub const ZERO: Self = Self(0);
    pub const PER_INCH: i32 = 14_400;
    pub const PER_HWP_UNIT: i32 = 2;

    #[inline]
    pub const fn new(raw: i32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> i32 {
        self.0
    }

    #[inline]
    pub const fn to_fixed(self) -> FixedLength {
        FixedLength::from_hwp5_legacy(self)
    }

    #[inline]
    pub const fn to_hwp_unit(self) -> HwpUnit {
        self.to_fixed().to_hwp_unit()
    }

    #[inline]
    pub const fn from_hwp_unit(u: HwpUnit) -> Self {
        Self(u.0.saturating_mul(Self::PER_HWP_UNIT))
    }

    #[inline]
    pub const fn to_emu(self) -> Emu {
        self.to_fixed().to_emu()
    }
}

/// HWP 3.x unit (`1/1800 inch` = `4 HWPUNIT` = `508 EMU`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Hwp3Unit(pub i32);

impl Hwp3Unit {
    pub const ZERO: Self = Self(0);
    pub const PER_INCH: i32 = 1_800;
    pub const HWP_UNITS_PER_HWP3: i32 = 4;

    #[inline]
    pub const fn new(raw: i32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> i32 {
        self.0
    }

    #[inline]
    pub const fn to_fixed(self) -> FixedLength {
        FixedLength::from_hwp3_unit(self)
    }

    #[inline]
    pub const fn to_hwp_unit(self) -> HwpUnit {
        HwpUnit(self.0.saturating_mul(Self::HWP_UNITS_PER_HWP3))
    }

    #[inline]
    pub const fn from_hwp_unit(u: HwpUnit) -> Self {
        FixedLength::from_hwp_unit(u).to_hwp3_unit()
    }

    #[inline]
    pub const fn to_emu(self) -> Emu {
        Emu((self.0 as i64).saturating_mul(508))
    }
}

/// Twentieth of a point (`1/1440 inch` = `5 HWPUNIT` = `635 EMU`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Twip(pub i32);

impl Twip {
    pub const ZERO: Self = Self(0);
    pub const PER_INCH: i32 = 1_440;
    pub const PER_PT: i32 = 20;
    pub const HWP_UNITS_PER_TWIP: i32 = 5;
    pub const EMU_PER_TWIP: i64 = 635;

    #[inline]
    pub const fn new(raw: i32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> i32 {
        self.0
    }

    #[inline]
    pub const fn to_fixed(self) -> FixedLength {
        FixedLength::from_twip(self)
    }

    #[inline]
    pub const fn to_hwp_unit(self) -> HwpUnit {
        HwpUnit(self.0.saturating_mul(Self::HWP_UNITS_PER_TWIP))
    }

    #[inline]
    pub const fn from_hwp_unit(u: HwpUnit) -> Self {
        FixedLength::from_hwp_unit(u).to_twip()
    }

    #[inline]
    pub const fn to_emu(self) -> Emu {
        Emu((self.0 as i64).saturating_mul(Self::EMU_PER_TWIP))
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        Pt(f64::from(self.0) / f64::from(Self::PER_PT))
    }
}

/// OOXML English Metric Unit (`1/914400 inch` = `1/36000 mm` = `1/12700 pt`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Emu(pub i64);

impl Emu {
    pub const ZERO: Self = Self(0);
    pub const PER_INCH: i64 = 914_400;
    pub const PER_CM: i64 = 360_000;
    pub const PER_MM: i64 = 36_000;
    pub const PER_Q: i64 = 9_000;
    pub const PER_PT: i64 = 12_700;
    pub const PER_CSS_PX: i64 = 9_525;
    pub const PER_TWIP: i64 = 635;
    pub const PER_HWP3_UNIT: i64 = 508;
    pub const PER_HWP_UNIT: i64 = 127;

    #[inline]
    pub const fn new(raw: i64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> i64 {
        self.0
    }

    #[inline]
    pub const fn to_fixed(self) -> FixedLength {
        FixedLength::from_emu(self)
    }

    #[inline]
    pub const fn from_hwp_unit(u: HwpUnit) -> Self {
        Self((u.0 as i64).saturating_mul(Self::PER_HWP_UNIT))
    }

    #[inline]
    pub const fn to_hwp_unit(self) -> HwpUnit {
        self.to_fixed().to_hwp_unit()
    }

    #[inline]
    pub const fn to_twip(self) -> Twip {
        self.to_fixed().to_twip()
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        Mm(self.0 as f64 / Self::PER_MM as f64)
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        Pt(self.0 as f64 / Self::PER_PT as f64)
    }

    #[inline]
    pub fn to_inch(self) -> Inch {
        Inch(self.0 as f64 / Self::PER_INCH as f64)
    }
}

/// DTP / PostScript / PDF point (`1/72 inch` = `100 HWPUNIT` = `12700 EMU`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
pub struct Pt(pub f64);

impl Pt {
    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_pt(self)
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        HwpUnit::from_pt(self.0)
    }

    #[inline]
    pub fn to_emu(self) -> Emu {
        Emu((self.0 * Emu::PER_PT as f64).round() as i64)
    }

    #[inline]
    pub fn to_twip(self) -> Twip {
        Twip((self.0 * 20.0).round() as i32)
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        Mm(self.0 * (25.4 / 72.0))
    }

    #[inline]
    pub fn to_didot(self) -> Didot {
        Didot(self.0 / FixedLength::DIDOT_IN_PT)
    }

    #[inline]
    pub fn to_cicero(self) -> Cicero {
        Cicero(self.to_didot().0 / FixedLength::DIDOT_PER_CICERO)
    }

    #[inline]
    pub fn to_q(self) -> Q {
        Q(self.to_mm().0 * 4.0)
    }
}

/// Millimeter (`1/25.4 inch` = `36000 EMU`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
pub struct Mm(pub f64);

impl Mm {
    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_mm(self)
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        HwpUnit::from_mm(self.0)
    }

    #[inline]
    pub fn to_emu(self) -> Emu {
        Emu((self.0 * Emu::PER_MM as f64).round() as i64)
    }

    #[inline]
    pub fn to_cm(self) -> Cm {
        Cm(self.0 / 10.0)
    }

    #[inline]
    pub fn to_inch(self) -> Inch {
        Inch(self.0 / 25.4)
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        Pt(self.0 * (72.0 / 25.4))
    }

    #[inline]
    pub fn to_q(self) -> Q {
        Q(self.0 * 4.0)
    }
}

/// Centimeter (`10 mm` = `360000 EMU`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
pub struct Cm(pub f64);

impl Cm {
    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_cm(self)
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        Mm(self.0 * 10.0)
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        HwpUnit::from_mm(self.0 * 10.0)
    }

    #[inline]
    pub fn to_emu(self) -> Emu {
        Emu((self.0 * Emu::PER_CM as f64).round() as i64)
    }

    #[inline]
    pub fn to_inch(self) -> Inch {
        Inch(self.0 / 2.54)
    }
}

/// International inch (`25.4 mm` = `72 pt` = `7200 HWPUNIT` = `914400 EMU`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
pub struct Inch(pub f64);

impl Inch {
    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_inch(self)
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        HwpUnit::from_inches(self.0)
    }

    #[inline]
    pub fn to_emu(self) -> Emu {
        Emu((self.0 * Emu::PER_INCH as f64).round() as i64)
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        Mm(self.0 * 25.4)
    }

    #[inline]
    pub fn to_cm(self) -> Cm {
        Cm(self.0 * 2.54)
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        Pt(self.0 * 72.0)
    }

    #[inline]
    pub fn to_px(self, dpi: f64) -> Px {
        Px::new(self.0 * dpi, dpi)
    }
}

/// Device pixels paired with an explicit DPI (defaulting to CSS 96 DPI).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Px {
    pub value: f64,
    pub dpi: f64,
}

impl Default for Px {
    fn default() -> Self {
        Self {
            value: 0.0,
            dpi: Self::CSS_DPI,
        }
    }
}

impl Px {
    pub const CSS_DPI: f64 = 96.0;
    pub const PDF_DPI: f64 = 72.0;
    pub const PRINT_300_DPI: f64 = 300.0;
    pub const PRINT_600_DPI: f64 = 600.0;

    #[inline]
    pub const fn new(value: f64, dpi: f64) -> Self {
        Self { value, dpi }
    }

    #[inline]
    pub const fn css(value: f64) -> Self {
        Self {
            value,
            dpi: Self::CSS_DPI,
        }
    }

    #[inline]
    pub const fn at_dpi(value: f64, dpi: f64) -> Self {
        Self { value, dpi }
    }

    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_px(self)
    }

    #[inline]
    pub fn to_inch(self) -> Inch {
        let dpi = if self.dpi > 0.0 {
            self.dpi
        } else {
            Self::CSS_DPI
        };
        Inch(self.value / dpi)
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        self.to_fixed().to_hwp_unit()
    }

    #[inline]
    pub fn to_emu(self) -> Emu {
        self.to_fixed().to_emu()
    }

    #[inline]
    pub fn resample(self, target_dpi: f64) -> Self {
        let src_dpi = if self.dpi > 0.0 {
            self.dpi
        } else {
            Self::CSS_DPI
        };
        Self {
            value: self.value * (target_dpi / src_dpi),
            dpi: target_dpi,
        }
    }
}

/// European Didot typographic point (`1238 / 1157 pt ≈ 0.375975 mm`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
pub struct Didot(pub f64);

impl Didot {
    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_didot(self)
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        Pt(self.0 * FixedLength::DIDOT_IN_PT)
    }

    #[inline]
    pub fn to_cicero(self) -> Cicero {
        Cicero(self.0 / FixedLength::DIDOT_PER_CICERO)
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        self.to_pt().to_mm()
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        self.to_fixed().to_hwp_unit()
    }
}

/// European Cicero typographic unit (`12 Didot ≈ 4.5117 mm`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
pub struct Cicero(pub f64);

impl Cicero {
    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_cicero(self)
    }

    #[inline]
    pub fn to_didot(self) -> Didot {
        Didot(self.0 * FixedLength::DIDOT_PER_CICERO)
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        self.to_didot().to_pt()
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        self.to_pt().to_mm()
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        self.to_fixed().to_hwp_unit()
    }
}

/// CJK phototypesetting unit *Q* (Kyu / 급 / 級, also Ha / 歯 `H`): exactly `0.25 mm` (`9000 EMU`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
pub struct Q(pub f64);

impl Q {
    pub const MM_PER_Q: f64 = 0.25;

    #[inline]
    pub fn to_fixed(self) -> FixedLength {
        FixedLength::from_q(self)
    }

    #[inline]
    pub fn to_mm(self) -> Mm {
        Mm(self.0 * Self::MM_PER_Q)
    }

    #[inline]
    pub fn to_pt(self) -> Pt {
        self.to_mm().to_pt()
    }

    #[inline]
    pub fn to_emu(self) -> Emu {
        Emu((self.0 * Emu::PER_Q as f64).round() as i64)
    }

    #[inline]
    pub fn to_hwp_unit(self) -> HwpUnit {
        self.to_fixed().to_hwp_unit()
    }
}

// ── Exact Lossless Integer `From` Implementations ───────────────────────────

impl From<HwpUnit> for FixedLength {
    #[inline]
    fn from(u: HwpUnit) -> Self {
        Self::from_hwp_unit(u)
    }
}

impl From<Hwp5LegacyUnit> for FixedLength {
    #[inline]
    fn from(u: Hwp5LegacyUnit) -> Self {
        Self::from_hwp5_legacy(u)
    }
}

impl From<Hwp3Unit> for FixedLength {
    #[inline]
    fn from(u: Hwp3Unit) -> Self {
        Self::from_hwp3_unit(u)
    }
}

impl From<Twip> for FixedLength {
    #[inline]
    fn from(t: Twip) -> Self {
        Self::from_twip(t)
    }
}

impl From<Emu> for FixedLength {
    #[inline]
    fn from(e: Emu) -> Self {
        Self::from_emu(e)
    }
}

impl From<HwpUnit> for Emu {
    #[inline]
    fn from(u: HwpUnit) -> Self {
        Self::from_hwp_unit(u)
    }
}

impl From<HwpUnit> for Hwp5LegacyUnit {
    #[inline]
    fn from(u: HwpUnit) -> Self {
        Self::from_hwp_unit(u)
    }
}

impl From<Hwp3Unit> for HwpUnit {
    #[inline]
    fn from(u: Hwp3Unit) -> Self {
        u.to_hwp_unit()
    }
}

impl From<Hwp3Unit> for Emu {
    #[inline]
    fn from(u: Hwp3Unit) -> Self {
        u.to_emu()
    }
}

impl From<Twip> for HwpUnit {
    #[inline]
    fn from(t: Twip) -> Self {
        t.to_hwp_unit()
    }
}

impl From<Twip> for Emu {
    #[inline]
    fn from(t: Twip) -> Self {
        t.to_emu()
    }
}

// ── Extension Trait on `crate::units::HwpUnit` ──────────────────────────────

/// Ergonomic conversion methods extending [`HwpUnit`] across the complete unit matrix.
pub trait HwpUnitExt: Sized {
    fn to_fixed(self) -> FixedLength;
    fn from_fixed(fixed: FixedLength) -> Self;

    fn from_hwp5_legacy(v: i32) -> Self;
    fn to_hwp5_legacy(self) -> Hwp5LegacyUnit;

    fn from_hwp3(v: i32) -> Self;
    fn to_hwp3(self) -> Hwp3Unit;

    fn from_twips(v: i32) -> Self;
    fn to_twips(self) -> Twip;

    fn from_emu(v: i64) -> Self;
    fn to_emu(self) -> Emu;

    fn from_cm(cm: f64) -> Self;
    fn to_cm(self) -> Cm;

    fn from_px_at_dpi(px: f64, dpi: f64) -> Self;
    fn to_px_at_dpi(self, dpi: f64) -> Px;

    fn from_didot(dd: f64) -> Self;
    fn to_didot(self) -> Didot;

    fn from_cicero(cc: f64) -> Self;
    fn to_cicero(self) -> Cicero;

    fn from_q(q: f64) -> Self;
    fn to_q(self) -> Q;
}

impl HwpUnitExt for HwpUnit {
    #[inline]
    fn to_fixed(self) -> FixedLength {
        FixedLength::from_hwp_unit(self)
    }

    #[inline]
    fn from_fixed(fixed: FixedLength) -> Self {
        fixed.to_hwp_unit()
    }

    #[inline]
    fn from_hwp5_legacy(v: i32) -> Self {
        Hwp5LegacyUnit(v).to_hwp_unit()
    }

    #[inline]
    fn to_hwp5_legacy(self) -> Hwp5LegacyUnit {
        Hwp5LegacyUnit::from_hwp_unit(self)
    }

    #[inline]
    fn from_hwp3(v: i32) -> Self {
        Hwp3Unit(v).to_hwp_unit()
    }

    #[inline]
    fn to_hwp3(self) -> Hwp3Unit {
        Hwp3Unit::from_hwp_unit(self)
    }

    #[inline]
    fn from_twips(v: i32) -> Self {
        Twip(v).to_hwp_unit()
    }

    #[inline]
    fn to_twips(self) -> Twip {
        Twip::from_hwp_unit(self)
    }

    #[inline]
    fn from_emu(v: i64) -> Self {
        Emu(v).to_hwp_unit()
    }

    #[inline]
    fn to_emu(self) -> Emu {
        Emu::from_hwp_unit(self)
    }

    #[inline]
    fn from_cm(cm: f64) -> Self {
        Cm(cm).to_hwp_unit()
    }

    #[inline]
    fn to_cm(self) -> Cm {
        self.to_fixed().to_cm()
    }

    #[inline]
    fn from_px_at_dpi(px: f64, dpi: f64) -> Self {
        Px::new(px, dpi).to_hwp_unit()
    }

    #[inline]
    fn to_px_at_dpi(self, dpi: f64) -> Px {
        self.to_fixed().to_px(dpi)
    }

    #[inline]
    fn from_didot(dd: f64) -> Self {
        Didot(dd).to_hwp_unit()
    }

    #[inline]
    fn to_didot(self) -> Didot {
        self.to_fixed().to_didot()
    }

    #[inline]
    fn from_cicero(cc: f64) -> Self {
        Cicero(cc).to_hwp_unit()
    }

    #[inline]
    fn to_cicero(self) -> Cicero {
        self.to_fixed().to_cicero()
    }

    #[inline]
    fn from_q(q: f64) -> Self {
        Q(q).to_hwp_unit()
    }

    #[inline]
    fn to_q(self) -> Q {
        self.to_fixed().to_q()
    }
}

// ── Standard Paper Sizes & Orientation Helpers ──────────────────────────────

/// Page orientation (`Portrait` = height ≥ width, `Landscape` = width ≥ height).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PaperOrientation {
    #[default]
    Portrait,
    Landscape,
}

impl PaperOrientation {
    #[inline]
    pub const fn is_landscape(self) -> bool {
        matches!(self, Self::Landscape)
    }

    #[inline]
    pub const fn is_portrait(self) -> bool {
        matches!(self, Self::Portrait)
    }

    #[inline]
    pub const fn flip(self) -> Self {
        match self {
            Self::Portrait => Self::Landscape,
            Self::Landscape => Self::Portrait,
        }
    }
}

/// Complete ISO, JIS, and North American paper size catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PaperSize {
    A3,
    #[default]
    A4,
    A5,
    /// ISO 216 B4 (`250 × 353 mm`).
    B4,
    /// ISO 216 B5 (`176 × 250 mm`).
    B5,
    /// JIS B4 (`257 × 364 mm`, standard in Korea/Japan).
    B4Jis,
    /// JIS B5 (`182 × 257 mm`, standard Korean 4×6 배판 / Hancom B5).
    B5Jis,
    /// US Letter (`8.5 × 11 in`).
    Letter,
    /// US Legal (`8.5 × 14 in`).
    Legal,
    /// US Executive (`7.25 × 10.5 in`).
    Executive,
    /// US Tabloid / Ledger (`11 × 17 in`).
    Tabloid,
    /// Arbitrary portrait `(width, height)` in `HwpUnit`.
    Custom {
        width: HwpUnit,
        height: HwpUnit,
    },
}

impl PaperSize {
    /// Spec alias matching `B5_JIS` naming.
    #[allow(non_upper_case_globals)]
    pub const B5_JIS: Self = Self::B5Jis;

    /// Spec alias matching `B4_JIS` naming.
    #[allow(non_upper_case_globals)]
    pub const B4_JIS: Self = Self::B4Jis;

    /// All built-in named paper sizes (excluding `Custom`).
    pub const ALL_STANDARD: [Self; 11] = [
        Self::A3,
        Self::A4,
        Self::A5,
        Self::B4,
        Self::B5,
        Self::B4Jis,
        Self::B5Jis,
        Self::Letter,
        Self::Legal,
        Self::Executive,
        Self::Tabloid,
    ];

    /// Canonical display name for this paper size.
    pub const fn name(self) -> &'static str {
        match self {
            Self::A3 => "A3",
            Self::A4 => "A4",
            Self::A5 => "A5",
            Self::B4 => "B4 (ISO)",
            Self::B5 => "B5 (ISO)",
            Self::B4Jis => "B4 (JIS)",
            Self::B5Jis => "B5 (JIS)",
            Self::Letter => "Letter",
            Self::Legal => "Legal",
            Self::Executive => "Executive",
            Self::Tabloid => "Tabloid",
            Self::Custom { .. } => "Custom",
        }
    }

    /// Exact portrait `(width, height)` in [`FixedLength`] ticks.
    pub fn portrait_fixed(self) -> (FixedLength, FixedLength) {
        match self {
            Self::A3 => (
                FixedLength::from_mm(Mm(297.0)),
                FixedLength::from_mm(Mm(420.0)),
            ),
            Self::A4 => (
                FixedLength::from_mm(Mm(210.0)),
                FixedLength::from_mm(Mm(297.0)),
            ),
            Self::A5 => (
                FixedLength::from_mm(Mm(148.0)),
                FixedLength::from_mm(Mm(210.0)),
            ),
            Self::B4 => (
                FixedLength::from_mm(Mm(250.0)),
                FixedLength::from_mm(Mm(353.0)),
            ),
            Self::B5 => (
                FixedLength::from_mm(Mm(176.0)),
                FixedLength::from_mm(Mm(250.0)),
            ),
            Self::B4Jis => (
                FixedLength::from_mm(Mm(257.0)),
                FixedLength::from_mm(Mm(364.0)),
            ),
            Self::B5Jis => (
                FixedLength::from_mm(Mm(182.0)),
                FixedLength::from_mm(Mm(257.0)),
            ),
            Self::Letter => (
                FixedLength::from_inch(Inch(8.5)),
                FixedLength::from_inch(Inch(11.0)),
            ),
            Self::Legal => (
                FixedLength::from_inch(Inch(8.5)),
                FixedLength::from_inch(Inch(14.0)),
            ),
            Self::Executive => (
                FixedLength::from_inch(Inch(7.25)),
                FixedLength::from_inch(Inch(10.5)),
            ),
            Self::Tabloid => (
                FixedLength::from_inch(Inch(11.0)),
                FixedLength::from_inch(Inch(17.0)),
            ),
            Self::Custom { width, height } => (
                FixedLength::from_hwp_unit(width),
                FixedLength::from_hwp_unit(height),
            ),
        }
    }

    /// Portrait `(width, height)` in [`HwpUnit`].
    pub fn portrait_hwp(self) -> (HwpUnit, HwpUnit) {
        let (w, h) = self.portrait_fixed();
        (w.to_hwp_unit(), h.to_hwp_unit())
    }

    /// Landscape `(width, height)` in [`HwpUnit`] (swapped so `width >= height`).
    pub fn landscape_hwp(self) -> (HwpUnit, HwpUnit) {
        let (w, h) = self.portrait_hwp();
        (h, w)
    }

    /// Dimensions in [`HwpUnit`] for the requested `orientation`.
    pub fn dimensions_hwp(self, orientation: PaperOrientation) -> (HwpUnit, HwpUnit) {
        match orientation {
            PaperOrientation::Portrait => self.portrait_hwp(),
            PaperOrientation::Landscape => self.landscape_hwp(),
        }
    }

    /// Dimensions in millimeters `(width_mm, height_mm)` for `orientation`.
    pub fn dimensions_mm(self, orientation: PaperOrientation) -> (Mm, Mm) {
        let (pw, ph) = self.portrait_fixed();
        match orientation {
            PaperOrientation::Portrait => (pw.to_mm(), ph.to_mm()),
            PaperOrientation::Landscape => (ph.to_mm(), pw.to_mm()),
        }
    }

    /// Dimensions in OOXML [`Emu`] `(width_emu, height_emu)` for `orientation`.
    pub fn dimensions_emu(self, orientation: PaperOrientation) -> (Emu, Emu) {
        let (pw, ph) = self.portrait_fixed();
        match orientation {
            PaperOrientation::Portrait => (pw.to_emu(), ph.to_emu()),
            PaperOrientation::Landscape => (ph.to_emu(), pw.to_emu()),
        }
    }

    /// Dimensions in PostScript [`Pt`] `(width_pt, height_pt)` for `orientation`.
    pub fn dimensions_pt(self, orientation: PaperOrientation) -> (Pt, Pt) {
        let (pw, ph) = self.portrait_fixed();
        match orientation {
            PaperOrientation::Portrait => (pw.to_pt(), ph.to_pt()),
            PaperOrientation::Landscape => (ph.to_pt(), pw.to_pt()),
        }
    }

    /// Build a Hancom-default [`PageDef`] for this paper size and orientation.
    ///
    /// Note: In Hancom's `PageDef`, `width` and `height` always store the portrait sheet
    /// dimensions while `landscape: bool` toggles orientation (`effective_width`/`effective_height`).
    pub fn to_page_def(self, orientation: PaperOrientation) -> PageDef {
        let (w, h) = self.portrait_hwp();
        PageDef {
            width: w,
            height: h,
            landscape: orientation.is_landscape(),
            margins: Margins {
                left: HwpUnit::from_mm(30.0),
                right: HwpUnit::from_mm(30.0),
                top: HwpUnit::from_mm(20.0),
                bottom: HwpUnit::from_mm(15.0),
            },
            header_margin: HwpUnit::from_mm(15.0),
            footer_margin: HwpUnit::from_mm(15.0),
            gutter: HwpUnit::ZERO,
        }
    }

    /// Identify a standard paper size and orientation from `(width, height)` within `tolerance`.
    pub fn detect(
        width: HwpUnit,
        height: HwpUnit,
        tolerance: HwpUnit,
    ) -> Option<(Self, PaperOrientation)> {
        let tol = tolerance.raw().abs();
        for &paper in &Self::ALL_STANDARD {
            let (pw, ph) = paper.portrait_hwp();
            if (width.raw() - pw.raw()).abs() <= tol && (height.raw() - ph.raw()).abs() <= tol {
                return Some((paper, PaperOrientation::Portrait));
            }
            if (width.raw() - ph.raw()).abs() <= tol && (height.raw() - pw.raw()).abs() <= tol {
                return Some((paper, PaperOrientation::Landscape));
            }
        }
        None
    }

    /// Parse a paper size name (case-insensitive, e.g. `"A4"`, `"B5_JIS"`, `"letter"`).
    pub fn from_name(s: &str) -> Option<Self> {
        match s
            .trim()
            .to_ascii_uppercase()
            .replace([' ', '-'], "_")
            .as_str()
        {
            "A3" => Some(Self::A3),
            "A4" => Some(Self::A4),
            "A5" => Some(Self::A5),
            "B4" | "B4_ISO" | "ISO_B4" => Some(Self::B4),
            "B5" | "B5_ISO" | "ISO_B5" => Some(Self::B5),
            "B4_JIS" | "JIS_B4" => Some(Self::B4Jis),
            "B5_JIS" | "JIS_B5" => Some(Self::B5Jis),
            "LETTER" | "US_LETTER" => Some(Self::Letter),
            "LEGAL" | "US_LEGAL" => Some(Self::Legal),
            "EXECUTIVE" => Some(Self::Executive),
            "TABLOID" | "LEDGER" => Some(Self::Tabloid),
            _ => None,
        }
    }
}

impl fmt::Display for PaperSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Custom { width, height } => {
                write!(f, "Custom({:.1}x{:.1}mm)", width.to_mm(), height.to_mm())
            }
            other => f.write_str(other.name()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_integer_unit_identities() {
        // 1 inch across every integer unit
        let one_inch = FixedLength::from_inch(Inch(1.0));
        assert_eq!(one_inch.ticks(), 1_828_800);
        assert_eq!(one_inch.to_hwp_unit(), HwpUnit(7_200));
        assert_eq!(one_inch.to_hwp5_legacy(), Hwp5LegacyUnit(14_400));
        assert_eq!(one_inch.to_hwp3_unit(), Hwp3Unit(1_800));
        assert_eq!(one_inch.to_twip(), Twip(1_440));
        assert_eq!(one_inch.to_emu(), Emu(914_400));
        assert!((one_inch.to_pt().0 - 72.0).abs() < 1e-12);
        assert!((one_inch.to_mm().0 - 25.4).abs() < 1e-12);
        assert!((one_inch.to_cm().0 - 2.54).abs() < 1e-12);
        assert!((one_inch.to_px(96.0).value - 96.0).abs() < 1e-12);
        assert!((one_inch.to_px(300.0).value - 300.0).abs() < 1e-12);
        assert!((one_inch.to_q().0 - 101.6).abs() < 1e-12);

        // Exact inter-unit integer ratios
        assert_eq!(Emu::from(HwpUnit(1)), Emu(127));
        assert_eq!(Hwp5LegacyUnit::from(HwpUnit(1)), Hwp5LegacyUnit(2));
        assert_eq!(HwpUnit::from(Hwp3Unit(1)), HwpUnit(4));
        assert_eq!(Emu::from(Hwp3Unit(1)), Emu(508));
        assert_eq!(HwpUnit::from(Twip(1)), HwpUnit(5));
        assert_eq!(Emu::from(Twip(1)), Emu(635));
        assert_eq!(Q(1.0).to_emu(), Emu(9_000));
        assert_eq!(Q(4.0).to_mm(), Mm(1.0));
        assert_eq!(Mm(1.0).to_emu(), Emu(36_000));
        assert_eq!(Cm(1.0).to_emu(), Emu(360_000));
        assert_eq!(Pt(1.0).to_emu(), Emu(12_700));
        assert_eq!(Pt(1.0).to_hwp_unit(), HwpUnit(100));
        assert_eq!(Pt(1.0).to_twip(), Twip(20));
    }

    #[test]
    fn lossless_roundtrips_and_negative_rounding() {
        for raw in [-10_000, -1, 0, 1, 100, 59_528, 84_188] {
            let u = HwpUnit(raw);
            assert_eq!(FixedLength::from(u).to_hwp_unit(), u);
            assert_eq!(HwpUnit::from_emu(u.to_emu().raw()), u);
            assert_eq!(HwpUnit::from_hwp5_legacy(u.to_hwp5_legacy().raw()), u);
            assert!(u.to_fixed().is_exact_hwp_unit());
            assert!(u.to_fixed().is_exact_emu());
        }

        // Hwp5Legacy odd half-unit rounds symmetrically away from zero
        assert_eq!(Hwp5LegacyUnit(1).to_hwp_unit(), HwpUnit(1));
        assert_eq!(Hwp5LegacyUnit(-1).to_hwp_unit(), HwpUnit(-1));
        assert_eq!(Hwp5LegacyUnit(3).to_hwp_unit(), HwpUnit(2));
        assert_eq!(Hwp5LegacyUnit(-3).to_hwp_unit(), HwpUnit(-2));
        assert!(!Hwp5LegacyUnit(1).to_fixed().is_exact_hwp_unit());
    }

    #[test]
    fn typographic_didot_cicero_q_and_dpi_px() {
        // 1 Cicero == 12 Didot (DIN 16507 / TeX: 1 dd ≈ 0.376065 mm, 1 cc ≈ 4.512780 mm)
        let cc = Cicero(1.0);
        assert!((cc.to_didot().0 - 12.0).abs() < 1e-12);
        assert!((cc.to_pt().0 - (12.0 * FixedLength::DIDOT_IN_PT)).abs() < 1e-10);
        assert!((cc.to_mm().0 - 4.512_780_3).abs() < 1e-5);

        // Round-trip Didot <-> Pt <-> FixedLength
        let dd = Didot(10.0);
        let back = dd.to_fixed().to_didot();
        assert!((back.0 - dd.0).abs() < 1e-4);

        // CJK Q unit: 12Q = 3.0 mm
        let q12 = Q(12.0);
        assert!((q12.to_mm().0 - 3.0).abs() < 1e-12);
        assert_eq!(q12.to_emu(), Emu(108_000));
        let hwp_q = HwpUnit::from_q(12.0);
        assert!((hwp_q.to_q().0 - 12.0).abs() < 0.02);

        // Arbitrary DPI pixel conversions & resampling
        let px300 = Px::at_dpi(300.0, 300.0);
        assert_eq!(px300.to_hwp_unit(), HwpUnit(7_200));
        assert_eq!(px300.to_emu(), Emu(914_400));
        let px96 = px300.resample(96.0);
        assert!((px96.value - 96.0).abs() < 1e-12);
        assert_eq!(HwpUnit::from_px_at_dpi(96.0, 96.0), HwpUnit(7_200));
        assert!((HwpUnit(7_200).to_px_at_dpi(600.0).value - 600.0).abs() < 1e-12);
    }

    #[test]
    fn standard_paper_sizes_and_orientation_helpers() {
        // Exact US inch paper sizes
        assert_eq!(
            PaperSize::Letter.portrait_hwp(),
            (HwpUnit(61_200), HwpUnit(79_200))
        );
        assert_eq!(
            PaperSize::Letter.landscape_hwp(),
            (HwpUnit(79_200), HwpUnit(61_200))
        );
        assert_eq!(
            PaperSize::Legal.portrait_hwp(),
            (HwpUnit(61_200), HwpUnit(100_800))
        );
        assert_eq!(
            PaperSize::Executive.portrait_hwp(),
            (HwpUnit(52_200), HwpUnit(75_600))
        );
        assert_eq!(
            PaperSize::Tabloid.portrait_hwp(),
            (HwpUnit(79_200), HwpUnit(122_400))
        );

        // ISO & JIS metric paper sizes
        let (a4_w, a4_h) = PaperSize::A4.dimensions_mm(PaperOrientation::Portrait);
        assert!((a4_w.0 - 210.0).abs() < 1e-9);
        assert!((a4_h.0 - 297.0).abs() < 1e-9);

        let (b5j_w, b5j_h) = PaperSize::B5_JIS.dimensions_mm(PaperOrientation::Landscape);
        assert!((b5j_w.0 - 257.0).abs() < 1e-9);
        assert!((b5j_h.0 - 182.0).abs() < 1e-9);

        // Detection matches HwpUnit::A4_WIDTH / A4_HEIGHT and PageDef
        let detected =
            PaperSize::detect(HwpUnit::A4_WIDTH, HwpUnit::A4_HEIGHT, HwpUnit::from_mm(0.5));
        assert_eq!(detected, Some((PaperSize::A4, PaperOrientation::Portrait)));

        let page_land = PaperSize::B5_JIS.to_page_def(PaperOrientation::Landscape);
        assert!(page_land.landscape);
        assert_eq!(
            (page_land.effective_width(), page_land.effective_height()),
            PaperSize::B5_JIS.landscape_hwp()
        );
        assert_eq!(
            PaperSize::detect(
                page_land.effective_width(),
                page_land.effective_height(),
                HwpUnit::from_mm(0.5),
            ),
            Some((PaperSize::B5Jis, PaperOrientation::Landscape))
        );

        assert_eq!(PaperSize::from_name("b5-jis"), Some(PaperSize::B5Jis));
        assert_eq!(PaperSize::from_name("Tabloid"), Some(PaperSize::Tabloid));
    }
}
