//! Complete pure-Rust OpenType `MATH` Binary Table Parser, Serializer & Layout Evaluator
//! (Microsoft OpenType `MATH` Specification v1.0).
//!
//! Parses and constructs:
//! - OpenType `MATH` Header v1.0 (`majorVersion`, `minorVersion`, subtable offsets)
//! - All 56 `MathConstants` fields (`ScriptPercentScaleDown` .. `RadicalDegreeBottomRaisePercent`)
//!   with full `MathValueRecord` and `DeviceTable` / `VariationIndex` support
//! - `MathGlyphInfo`: Coverage Format 1 & 2, `MathItalicsCorrectionInfo`,
//!   `MathTopAccentAttachment`, `ExtendedShapeCoverage`, and 4-corner staircase
//!   `MathKernInfo` cut-in kerning tables (`TopRight`, `TopLeft`, `BottomRight`, `BottomLeft`)
//! - `MathVariants`: `VertGlyphConstruction`, `HorizGlyphConstruction`, optical size-variant
//!   ladders, and `GlyphAssembly` part lists with connector-overlap solver
//! - SFNT container `MATH` + `head` extractor & synthetic SFNT/table builder for tests and
//!   fontless fallback presets (Latin Modern, Cambria Math, STIX Two Math, Hancom Eq).
//!
//! 100% pure Rust Edition 2024, zero `unsafe`, zero `std::time` (fully `wasm32`-safe).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::error::Hwp2xError;

/// Canonical 4-byte OpenType tag for the `MATH` table.
pub const OT_TAG_MATH: [u8; 4] = *b"MATH";
/// Canonical 4-byte OpenType tag for the `head` table (for `unitsPerEm` extraction).
pub const OT_TAG_HEAD: [u8; 4] = *b"head";

/// Bit flag in `GlyphPartRecord::part_flags` marking a repeatable extender glyph.
pub const EXTENDER_PART_FLAG: u16 = 0x0001;

/// Exact byte length of the OpenType `MATH` header (v1.0).
pub const MATH_HEADER_LEN: usize = 10;

/// Exact byte length of the 56-field `MathConstants` subtable body (excluding device tables).
pub const MATH_CONSTANTS_BODY_LEN: usize = 214;

/// Maximum extender repeat count during optical glyph assembly (DoS guard).
pub const MAX_ASSEMBLY_EXTENDER_REPEATS: usize = 256;

/// Maximum coverage glyph count accepted when parsing untrusted binaries (DoS guard).
const MAX_COVERAGE_GLYPHS: usize = 65_536;

/// Structured error returned by the OpenType `MATH` binary parser and serializer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MathTableError {
    /// Input buffer ended before the expected field or subtable completed.
    Truncated {
        context: &'static str,
        offset: usize,
        needed: usize,
        available: usize,
    },
    /// Unsupported `MATH` table version (expected `1.0`).
    InvalidVersion { major: u16, minor: u16 },
    /// Subtable offset pointed outside the table buffer.
    InvalidOffset {
        context: &'static str,
        offset: usize,
        table_len: usize,
    },
    /// Coverage subtable had a format other than `1` or `2`.
    InvalidCoverageFormat(u16),
    /// Coverage Format 2 range had `startGlyphID > endGlyphID` or exceeded limits.
    InvalidCoverageRange { start: u16, end: u16 },
    /// `DeviceTable` had an unknown `deltaFormat` or `startSize > endSize`.
    InvalidDeviceTable {
        start_size: u16,
        end_size: u16,
        delta_format: u16,
    },
    /// Staircase kerning table invariant violated (`kern_values.len() != correction_heights.len() + 1`).
    InvalidStaircaseLength { heights: usize, kerns: usize },
    /// `units_per_em` was zero.
    ZeroUnitsPerEm,
    /// `MATH` table not found inside the supplied SFNT font binary.
    TableNotFound,
    /// SFNT header or table directory was malformed.
    MalformedSfnt(&'static str),
    /// Encoded subtable offset exceeded the 16-bit OpenType `Offset16` limit (`65535`).
    OffsetOverflow {
        context: &'static str,
        offset: usize,
    },
}

impl fmt::Display for MathTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated {
                context,
                offset,
                needed,
                available,
            } => write!(
                f,
                "OpenType MATH truncated in {context} at offset {offset}: needed {needed} bytes, have {available}"
            ),
            Self::InvalidVersion { major, minor } => {
                write!(f, "unsupported OpenType MATH version {major}.{minor}")
            }
            Self::InvalidOffset {
                context,
                offset,
                table_len,
            } => write!(
                f,
                "OpenType MATH out-of-bounds offset in {context}: {offset} > {table_len}"
            ),
            Self::InvalidCoverageFormat(fmt_id) => {
                write!(f, "invalid OpenType Coverage format {fmt_id}")
            }
            Self::InvalidCoverageRange { start, end } => {
                write!(f, "invalid OpenType Coverage range {start}..={end}")
            }
            Self::InvalidDeviceTable {
                start_size,
                end_size,
                delta_format,
            } => write!(
                f,
                "invalid OpenType DeviceTable (start={start_size}, end={end_size}, format=0x{delta_format:04x})"
            ),
            Self::InvalidStaircaseLength { heights, kerns } => write!(
                f,
                "invalid MathKern staircase lengths: {heights} heights vs {kerns} kern values"
            ),
            Self::ZeroUnitsPerEm => write!(f, "OpenType unitsPerEm must be non-zero"),
            Self::TableNotFound => write!(f, "SFNT binary does not contain a MATH table"),
            Self::MalformedSfnt(reason) => write!(f, "malformed SFNT binary: {reason}"),
            Self::OffsetOverflow { context, offset } => {
                write!(
                    f,
                    "OpenType Offset16 overflow in {context}: {offset} > 65535"
                )
            }
        }
    }
}

impl std::error::Error for MathTableError {}

impl From<MathTableError> for Hwp2xError {
    fn from(err: MathTableError) -> Self {
        Hwp2xError::InvalidFormat(err.to_string())
    }
}

/// Result alias for OpenType `MATH` binary parsing and encoding operations.
pub type MathResult<T> = std::result::Result<T, MathTableError>;

// ---------------------------------------------------------------------------
// Safe Big-Endian Binary Reader & Writer
// ---------------------------------------------------------------------------

/// Bounds-checked big-endian binary reader over an immutable byte slice.
#[derive(Debug, Clone, Copy)]
struct BeReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BeReader<'a> {
    fn new(data: &'a [u8], offset: usize, context: &'static str) -> MathResult<Self> {
        if offset > data.len() {
            return Err(MathTableError::InvalidOffset {
                context,
                offset,
                table_len: data.len(),
            });
        }
        Ok(Self { data, pos: offset })
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_u16(&mut self, context: &'static str) -> MathResult<u16> {
        if self.remaining() < 2 {
            return Err(MathTableError::Truncated {
                context,
                offset: self.pos,
                needed: 2,
                available: self.remaining(),
            });
        }
        let val = u16::from_be_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        self.pos += 2;
        Ok(val)
    }

    fn read_i16(&mut self, context: &'static str) -> MathResult<i16> {
        Ok(self.read_u16(context)? as i16)
    }

    fn read_u32(&mut self, context: &'static str) -> MathResult<u32> {
        if self.remaining() < 4 {
            return Err(MathTableError::Truncated {
                context,
                offset: self.pos,
                needed: 4,
                available: self.remaining(),
            });
        }
        let val = u32::from_be_bytes([
            self.data[self.pos],
            self.data[self.pos + 1],
            self.data[self.pos + 2],
            self.data[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(val)
    }

    fn read_bytes<const N: usize>(&mut self, context: &'static str) -> MathResult<[u8; N]> {
        if self.remaining() < N {
            return Err(MathTableError::Truncated {
                context,
                offset: self.pos,
                needed: N,
                available: self.remaining(),
            });
        }
        let mut out = [0u8; N];
        out.copy_from_slice(&self.data[self.pos..self.pos + N]);
        self.pos += N;
        Ok(out)
    }

    fn read_math_value(
        &mut self,
        parent_base: usize,
        context: &'static str,
    ) -> MathResult<MathValueRecord> {
        let value = self.read_i16(context)?;
        let device_offset = self.read_u16(context)?;
        let device_table = if device_offset == 0 {
            None
        } else {
            let abs = parent_base.checked_add(usize::from(device_offset)).ok_or(
                MathTableError::InvalidOffset {
                    context,
                    offset: usize::MAX,
                    table_len: self.data.len(),
                },
            )?;
            Some(parse_device_table(self.data, abs)?)
        };
        Ok(MathValueRecord {
            value,
            device_table,
        })
    }
}

/// Big-endian binary writer with placeholder patching for `Offset16` subtable references.
#[derive(Debug, Default)]
struct BeWriter {
    buf: Vec<u8>,
}

impl BeWriter {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }

    fn len(&self) -> usize {
        self.buf.len()
    }

    fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn write_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn reserve_offset16(&mut self) -> usize {
        let slot = self.buf.len();
        self.write_u16(0);
        slot
    }

    fn patch_offset16(
        &mut self,
        slot: usize,
        base: usize,
        target: usize,
        context: &'static str,
    ) -> MathResult<()> {
        let rel = target
            .checked_sub(base)
            .ok_or(MathTableError::InvalidOffset {
                context,
                offset: target,
                table_len: self.buf.len(),
            })?;
        let off = u16::try_from(rel).map_err(|_| MathTableError::OffsetOverflow {
            context,
            offset: rel,
        })?;
        let bytes = off.to_be_bytes();
        self.buf[slot] = bytes[0];
        self.buf[slot + 1] = bytes[1];
        Ok(())
    }

    fn pad_to_4(&mut self) {
        while !self.buf.len().is_multiple_of(4) {
            self.buf.push(0);
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

// ---------------------------------------------------------------------------
// MathDeviceTable & MathValueRecord
// ---------------------------------------------------------------------------

/// OpenType `Device` (formats 1–3) or `VariationIndex` (format `0x8000`) table attached
/// to a [`MathValueRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MathDeviceTable {
    /// Pixel-size delta adjustments for ppem sizes in `[start_size, end_size]`.
    Device {
        start_size: u16,
        end_size: u16,
        /// Delta bit width format (`1` = 2-bit, `2` = 4-bit, `3` = 8-bit).
        delta_format: u16,
        /// Unpacked signed pixel deltas, one per ppem size from `start_size..=end_size`.
        deltas: Vec<i8>,
    },
    /// OpenType variable-font `VariationIndex` table (`deltaFormat == 0x8000`).
    VariationIndex {
        delta_set_outer_index: u16,
        delta_set_inner_index: u16,
    },
}

impl MathDeviceTable {
    /// Look up the integer pixel delta for a given `ppem` size (returns `0` if outside range
    /// or if this is a `VariationIndex` record).
    pub fn delta_for_ppem(&self, ppem: u16) -> i8 {
        match self {
            Self::Device {
                start_size,
                end_size,
                deltas,
                ..
            } => {
                if ppem < *start_size || ppem > *end_size {
                    return 0;
                }
                let idx = usize::from(ppem - *start_size);
                deltas.get(idx).copied().unwrap_or(0)
            }
            Self::VariationIndex { .. } => 0,
        }
    }

    /// Encode this `DeviceTable` / `VariationIndex` into `writer`.
    fn write_to(&self, writer: &mut BeWriter) {
        match self {
            Self::VariationIndex {
                delta_set_outer_index,
                delta_set_inner_index,
            } => {
                writer.write_u16(*delta_set_outer_index);
                writer.write_u16(*delta_set_inner_index);
                writer.write_u16(0x8000);
            }
            Self::Device {
                start_size,
                end_size,
                delta_format,
                deltas,
            } => {
                let fmt_id = match delta_format {
                    1..=3 => *delta_format,
                    _ => 3,
                };
                writer.write_u16(*start_size);
                writer.write_u16(*end_size);
                writer.write_u16(fmt_id);
                let count = usize::from(end_size.saturating_sub(*start_size)) + 1;
                let bits_per_val: usize = match fmt_id {
                    1 => 2,
                    2 => 4,
                    _ => 8,
                };
                let vals_per_word = 16 / bits_per_val;
                let mask: u16 = (1u16 << bits_per_val) - 1;
                let words = count.div_ceil(vals_per_word);
                for w in 0..words {
                    let mut word: u16 = 0;
                    for slot in 0..vals_per_word {
                        let idx = w * vals_per_word + slot;
                        let delta = deltas.get(idx).copied().unwrap_or(0);
                        let raw = (delta as i16 as u16) & mask;
                        let shift = 16 - (slot + 1) * bits_per_val;
                        word |= raw << shift;
                    }
                    writer.write_u16(word);
                }
            }
        }
    }
}

fn sign_extend(raw: u16, bits: u32) -> i8 {
    let shift = 16 - bits;
    (((raw << shift) as i16) >> shift) as i8
}

fn parse_device_table(data: &[u8], offset: usize) -> MathResult<MathDeviceTable> {
    let mut r = BeReader::new(data, offset, "DeviceTable")?;
    let start_size = r.read_u16("DeviceTable.startSize")?;
    let end_size = r.read_u16("DeviceTable.endSize")?;
    let delta_format = r.read_u16("DeviceTable.deltaFormat")?;

    if delta_format == 0x8000 {
        return Ok(MathDeviceTable::VariationIndex {
            delta_set_outer_index: start_size,
            delta_set_inner_index: end_size,
        });
    }

    if start_size > end_size || !matches!(delta_format, 1..=3) {
        return Err(MathTableError::InvalidDeviceTable {
            start_size,
            end_size,
            delta_format,
        });
    }

    let bits_per_val: u32 = match delta_format {
        1 => 2,
        2 => 4,
        3 => 8,
        _ => unreachable!(),
    };
    let vals_per_word = (16 / bits_per_val) as usize;
    let count = usize::from(end_size - start_size) + 1;
    let words = count.div_ceil(vals_per_word);
    let mask = (1u16 << bits_per_val) - 1;

    let mut deltas = Vec::with_capacity(count);
    for _ in 0..words {
        let word = r.read_u16("DeviceTable.deltaValue")?;
        for slot in 0..vals_per_word {
            if deltas.len() == count {
                break;
            }
            let shift = 16 - ((slot as u32 + 1) * bits_per_val);
            let raw = (word >> shift) & mask;
            deltas.push(sign_extend(raw, bits_per_val));
        }
    }

    Ok(MathDeviceTable::Device {
        start_size,
        end_size,
        delta_format,
        deltas,
    })
}

/// OpenType `MathValueRecord`: signed FUnit value paired with an optional pixel-delta
/// [`MathDeviceTable`] or variable-font `VariationIndex`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MathValueRecord {
    pub value: i16,
    pub device_table: Option<MathDeviceTable>,
}

impl MathValueRecord {
    /// Construct a plain `MathValueRecord` without a device table.
    #[inline]
    pub const fn new(value: i16) -> Self {
        Self {
            value,
            device_table: None,
        }
    }

    /// Construct a `MathValueRecord` with an attached [`MathDeviceTable`].
    pub const fn with_device(value: i16, device_table: MathDeviceTable) -> Self {
        Self {
            value,
            device_table: Some(device_table),
        }
    }

    /// Convert this record into CSS pixels at `font_size_px` and `units_per_em`, applying
    /// any matching `DeviceTable` pixel delta for `ppem = font_size_px.round()`.
    pub fn to_px(&self, font_size_px: f64, units_per_em: u16) -> f64 {
        let upm = f64::from(units_per_em.max(1));
        let base = f64::from(self.value) * (font_size_px / upm);
        let delta = self.device_table.as_ref().map_or(0.0, |dt| {
            let ppem = font_size_px.round().clamp(0.0, f64::from(u16::MAX)) as u16;
            f64::from(dt.delta_for_ppem(ppem))
        });
        base + delta
    }
}

// ---------------------------------------------------------------------------
// Coverage Table (Formats 1 and 2)
// ---------------------------------------------------------------------------

/// Parse an OpenType Coverage table (Format 1 glyph list or Format 2 glyph ranges)
/// into an ordered `Vec<u16>` where index `i` equals the coverage index of glyph `glyphs[i]`.
pub fn parse_coverage_table(data: &[u8], offset: usize) -> MathResult<Vec<u16>> {
    let mut r = BeReader::new(data, offset, "Coverage")?;
    let format = r.read_u16("Coverage.format")?;
    match format {
        1 => {
            let count = usize::from(r.read_u16("Coverage1.glyphCount")?);
            let mut glyphs = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                glyphs.push(r.read_u16("Coverage1.glyphID")?);
            }
            Ok(glyphs)
        }
        2 => {
            let range_count = usize::from(r.read_u16("Coverage2.rangeCount")?);
            let mut entries: Vec<(usize, u16)> = Vec::new();
            let mut max_cov_idx: usize = 0;
            for _ in 0..range_count {
                let start = r.read_u16("Coverage2.startGlyphID")?;
                let end = r.read_u16("Coverage2.endGlyphID")?;
                let start_cov = usize::from(r.read_u16("Coverage2.startCoverageIndex")?);
                if start > end {
                    return Err(MathTableError::InvalidCoverageRange { start, end });
                }
                let span = usize::from(end - start) + 1;
                if start_cov.saturating_add(span) > MAX_COVERAGE_GLYPHS {
                    return Err(MathTableError::InvalidCoverageRange { start, end });
                }
                for (delta, gid) in (start..=end).enumerate() {
                    let cov_idx = start_cov + delta;
                    max_cov_idx = max_cov_idx.max(cov_idx + 1);
                    entries.push((cov_idx, gid));
                }
            }
            let mut glyphs = vec![0u16; max_cov_idx];
            for (cov_idx, gid) in entries {
                if let Some(slot) = glyphs.get_mut(cov_idx) {
                    *slot = gid;
                }
            }
            Ok(glyphs)
        }
        other => Err(MathTableError::InvalidCoverageFormat(other)),
    }
}

/// Encode a sorted list of glyph IDs into the more compact of Coverage Format 1 or Format 2.
fn write_coverage_table(writer: &mut BeWriter, glyphs: &[u16], force_format2: bool) {
    let mut ranges: Vec<(u16, u16, u16)> = Vec::new();
    let mut cov_idx: usize = 0;
    let mut i = 0;
    while i < glyphs.len() {
        let start = glyphs[i];
        let mut end = start;
        let start_cov = cov_idx as u16;
        i += 1;
        cov_idx += 1;
        while i < glyphs.len() && glyphs[i] == end.saturating_add(1) && glyphs[i] != end {
            end = glyphs[i];
            i += 1;
            cov_idx += 1;
        }
        ranges.push((start, end, start_cov));
    }

    let fmt1_bytes = 4 + glyphs.len() * 2;
    let fmt2_bytes = 4 + ranges.len() * 6;
    if (force_format2 || fmt2_bytes < fmt1_bytes) && !ranges.is_empty() {
        writer.write_u16(2);
        writer.write_u16(ranges.len() as u16);
        for (start, end, start_cov) in ranges {
            writer.write_u16(start);
            writer.write_u16(end);
            writer.write_u16(start_cov);
        }
    } else {
        writer.write_u16(1);
        writer.write_u16(glyphs.len() as u16);
        for &g in glyphs {
            writer.write_u16(g);
        }
    }
}

// ---------------------------------------------------------------------------
// All 56 MathConstants
// ---------------------------------------------------------------------------

/// Identifier enum for every one of the 56 OpenType `MATH` `MathConstants` fields
/// in exact specification order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathConstantId {
    ScriptPercentScaleDown,
    ScriptScriptPercentScaleDown,
    DelimitedSubFormulaMinHeight,
    DisplayOperatorMinHeight,
    MathLeading,
    AxisHeight,
    AccentBaseHeight,
    FlattenedAccentBaseHeight,
    SubscriptShiftDown,
    SubscriptTopMax,
    SubscriptBaselineDropMin,
    SuperscriptShiftUp,
    SuperscriptShiftUpCramped,
    SuperscriptBottomMin,
    SuperscriptBaselineDropMax,
    SubSuperscriptGapMin,
    SuperscriptBottomMaxWithSubscript,
    SpaceAfterScript,
    UpperLimitGapMin,
    UpperLimitBaselineRiseMin,
    LowerLimitGapMin,
    LowerLimitBaselineDropMin,
    StackTopShiftUp,
    StackTopDisplayStyleShiftUp,
    StackBottomShiftDown,
    StackBottomDisplayStyleShiftDown,
    StackGapMin,
    StackDisplayStyleGapMin,
    StretchStackTopShiftUp,
    StretchStackBottomShiftDown,
    StretchStackGapAboveMin,
    StretchStackGapBelowMin,
    FractionNumeratorShiftUp,
    FractionNumeratorDisplayStyleShiftUp,
    FractionDenominatorShiftDown,
    FractionDenominatorDisplayStyleShiftDown,
    FractionNumeratorGapMin,
    FractionNumDisplayStyleGapMin,
    FractionRuleThickness,
    FractionDenominatorGapMin,
    FractionDenomDisplayStyleGapMin,
    SkewedFractionHorizontalGap,
    SkewedFractionVerticalGap,
    OverbarVerticalGap,
    OverbarRuleThickness,
    OverbarExtraAscender,
    UnderbarVerticalGap,
    UnderbarRuleThickness,
    UnderbarExtraDescender,
    RadicalVerticalGap,
    RadicalDisplayStyleVerticalGap,
    RadicalRuleThickness,
    RadicalExtraAscender,
    RadicalKernBeforeDegree,
    RadicalKernAfterDegree,
    RadicalDegreeBottomRaisePercent,
}

impl MathConstantId {
    /// All 56 OpenType `MathConstants` identifiers in canonical specification order.
    pub const ALL: [Self; 56] = [
        Self::ScriptPercentScaleDown,
        Self::ScriptScriptPercentScaleDown,
        Self::DelimitedSubFormulaMinHeight,
        Self::DisplayOperatorMinHeight,
        Self::MathLeading,
        Self::AxisHeight,
        Self::AccentBaseHeight,
        Self::FlattenedAccentBaseHeight,
        Self::SubscriptShiftDown,
        Self::SubscriptTopMax,
        Self::SubscriptBaselineDropMin,
        Self::SuperscriptShiftUp,
        Self::SuperscriptShiftUpCramped,
        Self::SuperscriptBottomMin,
        Self::SuperscriptBaselineDropMax,
        Self::SubSuperscriptGapMin,
        Self::SuperscriptBottomMaxWithSubscript,
        Self::SpaceAfterScript,
        Self::UpperLimitGapMin,
        Self::UpperLimitBaselineRiseMin,
        Self::LowerLimitGapMin,
        Self::LowerLimitBaselineDropMin,
        Self::StackTopShiftUp,
        Self::StackTopDisplayStyleShiftUp,
        Self::StackBottomShiftDown,
        Self::StackBottomDisplayStyleShiftDown,
        Self::StackGapMin,
        Self::StackDisplayStyleGapMin,
        Self::StretchStackTopShiftUp,
        Self::StretchStackBottomShiftDown,
        Self::StretchStackGapAboveMin,
        Self::StretchStackGapBelowMin,
        Self::FractionNumeratorShiftUp,
        Self::FractionNumeratorDisplayStyleShiftUp,
        Self::FractionDenominatorShiftDown,
        Self::FractionDenominatorDisplayStyleShiftDown,
        Self::FractionNumeratorGapMin,
        Self::FractionNumDisplayStyleGapMin,
        Self::FractionRuleThickness,
        Self::FractionDenominatorGapMin,
        Self::FractionDenomDisplayStyleGapMin,
        Self::SkewedFractionHorizontalGap,
        Self::SkewedFractionVerticalGap,
        Self::OverbarVerticalGap,
        Self::OverbarRuleThickness,
        Self::OverbarExtraAscender,
        Self::UnderbarVerticalGap,
        Self::UnderbarRuleThickness,
        Self::UnderbarExtraDescender,
        Self::RadicalVerticalGap,
        Self::RadicalDisplayStyleVerticalGap,
        Self::RadicalRuleThickness,
        Self::RadicalExtraAscender,
        Self::RadicalKernBeforeDegree,
        Self::RadicalKernAfterDegree,
        Self::RadicalDegreeBottomRaisePercent,
    ];

    /// Canonical OpenType specification field name.
    pub const fn spec_name(self) -> &'static str {
        match self {
            Self::ScriptPercentScaleDown => "scriptPercentScaleDown",
            Self::ScriptScriptPercentScaleDown => "scriptScriptPercentScaleDown",
            Self::DelimitedSubFormulaMinHeight => "delimitedSubFormulaMinHeight",
            Self::DisplayOperatorMinHeight => "displayOperatorMinHeight",
            Self::MathLeading => "mathLeading",
            Self::AxisHeight => "axisHeight",
            Self::AccentBaseHeight => "accentBaseHeight",
            Self::FlattenedAccentBaseHeight => "flattenedAccentBaseHeight",
            Self::SubscriptShiftDown => "subscriptShiftDown",
            Self::SubscriptTopMax => "subscriptTopMax",
            Self::SubscriptBaselineDropMin => "subscriptBaselineDropMin",
            Self::SuperscriptShiftUp => "superscriptShiftUp",
            Self::SuperscriptShiftUpCramped => "superscriptShiftUpCramped",
            Self::SuperscriptBottomMin => "superscriptBottomMin",
            Self::SuperscriptBaselineDropMax => "superscriptBaselineDropMax",
            Self::SubSuperscriptGapMin => "subSuperscriptGapMin",
            Self::SuperscriptBottomMaxWithSubscript => "superscriptBottomMaxWithSubscript",
            Self::SpaceAfterScript => "spaceAfterScript",
            Self::UpperLimitGapMin => "upperLimitGapMin",
            Self::UpperLimitBaselineRiseMin => "upperLimitBaselineRiseMin",
            Self::LowerLimitGapMin => "lowerLimitGapMin",
            Self::LowerLimitBaselineDropMin => "lowerLimitBaselineDropMin",
            Self::StackTopShiftUp => "stackTopShiftUp",
            Self::StackTopDisplayStyleShiftUp => "stackTopDisplayStyleShiftUp",
            Self::StackBottomShiftDown => "stackBottomShiftDown",
            Self::StackBottomDisplayStyleShiftDown => "stackBottomDisplayStyleShiftDown",
            Self::StackGapMin => "stackGapMin",
            Self::StackDisplayStyleGapMin => "stackDisplayStyleGapMin",
            Self::StretchStackTopShiftUp => "stretchStackTopShiftUp",
            Self::StretchStackBottomShiftDown => "stretchStackBottomShiftDown",
            Self::StretchStackGapAboveMin => "stretchStackGapAboveMin",
            Self::StretchStackGapBelowMin => "stretchStackGapBelowMin",
            Self::FractionNumeratorShiftUp => "fractionNumeratorShiftUp",
            Self::FractionNumeratorDisplayStyleShiftUp => "fractionNumeratorDisplayStyleShiftUp",
            Self::FractionDenominatorShiftDown => "fractionDenominatorShiftDown",
            Self::FractionDenominatorDisplayStyleShiftDown => {
                "fractionDenominatorDisplayStyleShiftDown"
            }
            Self::FractionNumeratorGapMin => "fractionNumeratorGapMin",
            Self::FractionNumDisplayStyleGapMin => "fractionNumDisplayStyleGapMin",
            Self::FractionRuleThickness => "fractionRuleThickness",
            Self::FractionDenominatorGapMin => "fractionDenominatorGapMin",
            Self::FractionDenomDisplayStyleGapMin => "fractionDenomDisplayStyleGapMin",
            Self::SkewedFractionHorizontalGap => "skewedFractionHorizontalGap",
            Self::SkewedFractionVerticalGap => "skewedFractionVerticalGap",
            Self::OverbarVerticalGap => "overbarVerticalGap",
            Self::OverbarRuleThickness => "overbarRuleThickness",
            Self::OverbarExtraAscender => "overbarExtraAscender",
            Self::UnderbarVerticalGap => "underbarVerticalGap",
            Self::UnderbarRuleThickness => "underbarRuleThickness",
            Self::UnderbarExtraDescender => "underbarExtraDescender",
            Self::RadicalVerticalGap => "radicalVerticalGap",
            Self::RadicalDisplayStyleVerticalGap => "radicalDisplayStyleVerticalGap",
            Self::RadicalRuleThickness => "radicalRuleThickness",
            Self::RadicalExtraAscender => "radicalExtraAscender",
            Self::RadicalKernBeforeDegree => "radicalKernBeforeDegree",
            Self::RadicalKernAfterDegree => "radicalKernAfterDegree",
            Self::RadicalDegreeBottomRaisePercent => "radicalDegreeBottomRaisePercent",
        }
    }

    /// Returns `true` if this constant represents a percentage rather than a FUnit distance.
    pub const fn is_percentage(self) -> bool {
        matches!(
            self,
            Self::ScriptPercentScaleDown
                | Self::ScriptScriptPercentScaleDown
                | Self::RadicalDegreeBottomRaisePercent
        )
    }
}

/// Complete 56-field OpenType `MathConstants` subtable preserving full [`MathValueRecord`]
/// device/variation tables for all 51 distance records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTypeMathConstants {
    // 1–2: Script scaling percentages
    pub script_percent_scale_down: i16,
    pub script_script_percent_scale_down: i16,
    // 3–4: Minimum heights (u16 FUnits)
    pub delimited_sub_formula_min_height: u16,
    pub display_operator_min_height: u16,
    // 5–8: General axis & accents
    pub math_leading: MathValueRecord,
    pub axis_height: MathValueRecord,
    pub accent_base_height: MathValueRecord,
    pub flattened_accent_base_height: MathValueRecord,
    // 9–18: Subscripts & superscripts
    pub subscript_shift_down: MathValueRecord,
    pub subscript_top_max: MathValueRecord,
    pub subscript_baseline_drop_min: MathValueRecord,
    pub superscript_shift_up: MathValueRecord,
    pub superscript_shift_up_cramped: MathValueRecord,
    pub superscript_bottom_min: MathValueRecord,
    pub superscript_baseline_drop_max: MathValueRecord,
    pub sub_superscript_gap_min: MathValueRecord,
    pub superscript_bottom_max_with_subscript: MathValueRecord,
    pub space_after_script: MathValueRecord,
    // 19–22: Limits
    pub upper_limit_gap_min: MathValueRecord,
    pub upper_limit_baseline_rise_min: MathValueRecord,
    pub lower_limit_gap_min: MathValueRecord,
    pub lower_limit_baseline_drop_min: MathValueRecord,
    // 23–28: Stacks
    pub stack_top_shift_up: MathValueRecord,
    pub stack_top_display_style_shift_up: MathValueRecord,
    pub stack_bottom_shift_down: MathValueRecord,
    pub stack_bottom_display_style_shift_down: MathValueRecord,
    pub stack_gap_min: MathValueRecord,
    pub stack_display_style_gap_min: MathValueRecord,
    // 29–32: Stretch stacks
    pub stretch_stack_top_shift_up: MathValueRecord,
    pub stretch_stack_bottom_shift_down: MathValueRecord,
    pub stretch_stack_gap_above_min: MathValueRecord,
    pub stretch_stack_gap_below_min: MathValueRecord,
    // 33–43: Fractions
    pub fraction_numerator_shift_up: MathValueRecord,
    pub fraction_numerator_display_style_shift_up: MathValueRecord,
    pub fraction_denominator_shift_down: MathValueRecord,
    pub fraction_denominator_display_style_shift_down: MathValueRecord,
    pub fraction_numerator_gap_min: MathValueRecord,
    pub fraction_num_display_style_gap_min: MathValueRecord,
    pub fraction_rule_thickness: MathValueRecord,
    pub fraction_denominator_gap_min: MathValueRecord,
    pub fraction_denom_display_style_gap_min: MathValueRecord,
    pub skewed_fraction_horizontal_gap: MathValueRecord,
    pub skewed_fraction_vertical_gap: MathValueRecord,
    // 44–49: Overbar & underbar
    pub overbar_vertical_gap: MathValueRecord,
    pub overbar_rule_thickness: MathValueRecord,
    pub overbar_extra_ascender: MathValueRecord,
    pub underbar_vertical_gap: MathValueRecord,
    pub underbar_rule_thickness: MathValueRecord,
    pub underbar_extra_descender: MathValueRecord,
    // 50–56: Radicals
    pub radical_vertical_gap: MathValueRecord,
    pub radical_display_style_vertical_gap: MathValueRecord,
    pub radical_rule_thickness: MathValueRecord,
    pub radical_extra_ascender: MathValueRecord,
    pub radical_kern_before_degree: MathValueRecord,
    pub radical_kern_after_degree: MathValueRecord,
    pub radical_degree_bottom_raise_percent: i16,
}

impl Default for OpenTypeMathConstants {
    fn default() -> Self {
        Self::latin_modern_defaults(1000)
    }
}

impl OpenTypeMathConstants {
    /// Latin Modern / Computer Modern fallback constants (1000 UPM baseline, linearly scaled).
    pub fn latin_modern_defaults(units_per_em: u16) -> Self {
        let upm = f64::from(units_per_em.max(1));
        let mv = |v: i16| MathValueRecord::new((f64::from(v) * upm / 1000.0).round() as i16);
        let su = |v: u16| (f64::from(v) * upm / 1000.0).round() as u16;
        Self {
            script_percent_scale_down: 70,
            script_script_percent_scale_down: 50,
            delimited_sub_formula_min_height: su(1500),
            display_operator_min_height: su(1300),
            math_leading: mv(160),
            axis_height: mv(250),
            accent_base_height: mv(450),
            flattened_accent_base_height: mv(664),
            subscript_shift_down: mv(247),
            subscript_top_max: mv(344),
            subscript_baseline_drop_min: mv(50),
            superscript_shift_up: mv(413),
            superscript_shift_up_cramped: mv(289),
            superscript_bottom_min: mv(108),
            superscript_baseline_drop_max: mv(386),
            sub_superscript_gap_min: mv(160),
            superscript_bottom_max_with_subscript: mv(344),
            space_after_script: mv(42),
            upper_limit_gap_min: mv(200),
            upper_limit_baseline_rise_min: mv(111),
            lower_limit_gap_min: mv(167),
            lower_limit_baseline_drop_min: mv(600),
            stack_top_shift_up: mv(444),
            stack_top_display_style_shift_up: mv(677),
            stack_bottom_shift_down: mv(345),
            stack_bottom_display_style_shift_down: mv(686),
            stack_gap_min: mv(120),
            stack_display_style_gap_min: mv(280),
            stretch_stack_top_shift_up: mv(111),
            stretch_stack_bottom_shift_down: mv(600),
            stretch_stack_gap_above_min: mv(200),
            stretch_stack_gap_below_min: mv(167),
            fraction_numerator_shift_up: mv(394),
            fraction_numerator_display_style_shift_up: mv(677),
            fraction_denominator_shift_down: mv(345),
            fraction_denominator_display_style_shift_down: mv(686),
            fraction_numerator_gap_min: mv(40),
            fraction_num_display_style_gap_min: mv(120),
            fraction_rule_thickness: mv(40),
            fraction_denominator_gap_min: mv(40),
            fraction_denom_display_style_gap_min: mv(120),
            skewed_fraction_horizontal_gap: mv(350),
            skewed_fraction_vertical_gap: mv(96),
            overbar_vertical_gap: mv(120),
            overbar_rule_thickness: mv(40),
            overbar_extra_ascender: mv(40),
            underbar_vertical_gap: mv(120),
            underbar_rule_thickness: mv(40),
            underbar_extra_descender: mv(40),
            radical_vertical_gap: mv(50),
            radical_display_style_vertical_gap: mv(148),
            radical_rule_thickness: mv(40),
            radical_extra_ascender: mv(40),
            radical_kern_before_degree: mv(278),
            radical_kern_after_degree: mv(-556),
            radical_degree_bottom_raise_percent: 60,
        }
    }

    /// Cambria Math-inspired optical constants (2048 UPM standard, linearly scaled).
    pub fn cambria_math_defaults(units_per_em: u16) -> Self {
        let upm = f64::from(units_per_em.max(1));
        let mv = |v: i16| MathValueRecord::new((f64::from(v) * upm / 2048.0).round() as i16);
        let su = |v: u16| (f64::from(v) * upm / 2048.0).round() as u16;
        Self {
            script_percent_scale_down: 73,
            script_script_percent_scale_down: 60,
            delimited_sub_formula_min_height: su(3072),
            display_operator_min_height: su(2660),
            math_leading: mv(330),
            axis_height: mv(566),
            accent_base_height: mv(980),
            flattened_accent_base_height: mv(1400),
            subscript_shift_down: mv(505),
            subscript_top_max: mv(744),
            subscript_baseline_drop_min: mv(120),
            superscript_shift_up: mv(860),
            superscript_shift_up_cramped: mv(610),
            superscript_bottom_min: mv(235),
            superscript_baseline_drop_max: mv(770),
            sub_superscript_gap_min: mv(340),
            superscript_bottom_max_with_subscript: mv(744),
            space_after_script: mv(86),
            upper_limit_gap_min: mv(380),
            upper_limit_baseline_rise_min: mv(240),
            lower_limit_gap_min: mv(350),
            lower_limit_baseline_drop_min: mv(1200),
            stack_top_shift_up: mv(910),
            stack_top_display_style_shift_up: mv(1390),
            stack_bottom_shift_down: mv(720),
            stack_bottom_display_style_shift_down: mv(1410),
            stack_gap_min: mv(260),
            stack_display_style_gap_min: mv(580),
            stretch_stack_top_shift_up: mv(240),
            stretch_stack_bottom_shift_down: mv(1200),
            stretch_stack_gap_above_min: mv(380),
            stretch_stack_gap_below_min: mv(350),
            fraction_numerator_shift_up: mv(810),
            fraction_numerator_display_style_shift_up: mv(1380),
            fraction_denominator_shift_down: mv(710),
            fraction_denominator_display_style_shift_down: mv(1400),
            fraction_numerator_gap_min: mv(130),
            fraction_num_display_style_gap_min: mv(290),
            fraction_rule_thickness: mv(130),
            fraction_denominator_gap_min: mv(130),
            fraction_denom_display_style_gap_min: mv(290),
            skewed_fraction_horizontal_gap: mv(716),
            skewed_fraction_vertical_gap: mv(200),
            overbar_vertical_gap: mv(280),
            overbar_rule_thickness: mv(130),
            overbar_extra_ascender: mv(130),
            underbar_vertical_gap: mv(280),
            underbar_rule_thickness: mv(130),
            underbar_extra_descender: mv(130),
            radical_vertical_gap: mv(140),
            radical_display_style_vertical_gap: mv(310),
            radical_rule_thickness: mv(130),
            radical_extra_ascender: mv(130),
            radical_kern_before_degree: mv(420),
            radical_kern_after_degree: mv(-1140),
            radical_degree_bottom_raise_percent: 62,
        }
    }

    /// STIX Two Math-inspired constants (1000 UPM standard, linearly scaled).
    pub fn stix_two_math_defaults(units_per_em: u16) -> Self {
        let mut c = Self::latin_modern_defaults(units_per_em);
        let scale = f64::from(units_per_em.max(1)) / 1000.0;
        let mv = |v: i16| MathValueRecord::new((f64::from(v) * scale).round() as i16);
        c.script_percent_scale_down = 70;
        c.script_script_percent_scale_down = 55;
        c.axis_height = mv(258);
        c.fraction_rule_thickness = mv(68);
        c.overbar_rule_thickness = mv(68);
        c.underbar_rule_thickness = mv(68);
        c.radical_rule_thickness = mv(60);
        c.radical_vertical_gap = mv(68);
        c.radical_display_style_vertical_gap = mv(164);
        c.radical_degree_bottom_raise_percent = 65;
        c
    }

    /// Hancom EqEdit-calibrated math constants (balanced for Korean/Latin mixed equations).
    pub fn hancom_eq_defaults(units_per_em: u16) -> Self {
        let mut c = Self::stix_two_math_defaults(units_per_em);
        let scale = f64::from(units_per_em.max(1)) / 1000.0;
        let mv = |v: i16| MathValueRecord::new((f64::from(v) * scale).round() as i16);
        c.script_percent_scale_down = 72;
        c.script_script_percent_scale_down = 54;
        c.axis_height = mv(262);
        c.fraction_rule_thickness = mv(55);
        c.radical_rule_thickness = mv(55);
        c.radical_kern_before_degree = mv(240);
        c.radical_kern_after_degree = mv(-520);
        c.radical_degree_bottom_raise_percent = 62;
        c
    }

    /// Retrieve any of the 56 constants as a signed `i32` raw value (FUnits or percentage).
    pub fn get_raw(&self, id: MathConstantId) -> i32 {
        match id {
            MathConstantId::ScriptPercentScaleDown => i32::from(self.script_percent_scale_down),
            MathConstantId::ScriptScriptPercentScaleDown => {
                i32::from(self.script_script_percent_scale_down)
            }
            MathConstantId::DelimitedSubFormulaMinHeight => {
                i32::from(self.delimited_sub_formula_min_height)
            }
            MathConstantId::DisplayOperatorMinHeight => i32::from(self.display_operator_min_height),
            MathConstantId::MathLeading => i32::from(self.math_leading.value),
            MathConstantId::AxisHeight => i32::from(self.axis_height.value),
            MathConstantId::AccentBaseHeight => i32::from(self.accent_base_height.value),
            MathConstantId::FlattenedAccentBaseHeight => {
                i32::from(self.flattened_accent_base_height.value)
            }
            MathConstantId::SubscriptShiftDown => i32::from(self.subscript_shift_down.value),
            MathConstantId::SubscriptTopMax => i32::from(self.subscript_top_max.value),
            MathConstantId::SubscriptBaselineDropMin => {
                i32::from(self.subscript_baseline_drop_min.value)
            }
            MathConstantId::SuperscriptShiftUp => i32::from(self.superscript_shift_up.value),
            MathConstantId::SuperscriptShiftUpCramped => {
                i32::from(self.superscript_shift_up_cramped.value)
            }
            MathConstantId::SuperscriptBottomMin => i32::from(self.superscript_bottom_min.value),
            MathConstantId::SuperscriptBaselineDropMax => {
                i32::from(self.superscript_baseline_drop_max.value)
            }
            MathConstantId::SubSuperscriptGapMin => i32::from(self.sub_superscript_gap_min.value),
            MathConstantId::SuperscriptBottomMaxWithSubscript => {
                i32::from(self.superscript_bottom_max_with_subscript.value)
            }
            MathConstantId::SpaceAfterScript => i32::from(self.space_after_script.value),
            MathConstantId::UpperLimitGapMin => i32::from(self.upper_limit_gap_min.value),
            MathConstantId::UpperLimitBaselineRiseMin => {
                i32::from(self.upper_limit_baseline_rise_min.value)
            }
            MathConstantId::LowerLimitGapMin => i32::from(self.lower_limit_gap_min.value),
            MathConstantId::LowerLimitBaselineDropMin => {
                i32::from(self.lower_limit_baseline_drop_min.value)
            }
            MathConstantId::StackTopShiftUp => i32::from(self.stack_top_shift_up.value),
            MathConstantId::StackTopDisplayStyleShiftUp => {
                i32::from(self.stack_top_display_style_shift_up.value)
            }
            MathConstantId::StackBottomShiftDown => i32::from(self.stack_bottom_shift_down.value),
            MathConstantId::StackBottomDisplayStyleShiftDown => {
                i32::from(self.stack_bottom_display_style_shift_down.value)
            }
            MathConstantId::StackGapMin => i32::from(self.stack_gap_min.value),
            MathConstantId::StackDisplayStyleGapMin => {
                i32::from(self.stack_display_style_gap_min.value)
            }
            MathConstantId::StretchStackTopShiftUp => {
                i32::from(self.stretch_stack_top_shift_up.value)
            }
            MathConstantId::StretchStackBottomShiftDown => {
                i32::from(self.stretch_stack_bottom_shift_down.value)
            }
            MathConstantId::StretchStackGapAboveMin => {
                i32::from(self.stretch_stack_gap_above_min.value)
            }
            MathConstantId::StretchStackGapBelowMin => {
                i32::from(self.stretch_stack_gap_below_min.value)
            }
            MathConstantId::FractionNumeratorShiftUp => {
                i32::from(self.fraction_numerator_shift_up.value)
            }
            MathConstantId::FractionNumeratorDisplayStyleShiftUp => {
                i32::from(self.fraction_numerator_display_style_shift_up.value)
            }
            MathConstantId::FractionDenominatorShiftDown => {
                i32::from(self.fraction_denominator_shift_down.value)
            }
            MathConstantId::FractionDenominatorDisplayStyleShiftDown => {
                i32::from(self.fraction_denominator_display_style_shift_down.value)
            }
            MathConstantId::FractionNumeratorGapMin => {
                i32::from(self.fraction_numerator_gap_min.value)
            }
            MathConstantId::FractionNumDisplayStyleGapMin => {
                i32::from(self.fraction_num_display_style_gap_min.value)
            }
            MathConstantId::FractionRuleThickness => i32::from(self.fraction_rule_thickness.value),
            MathConstantId::FractionDenominatorGapMin => {
                i32::from(self.fraction_denominator_gap_min.value)
            }
            MathConstantId::FractionDenomDisplayStyleGapMin => {
                i32::from(self.fraction_denom_display_style_gap_min.value)
            }
            MathConstantId::SkewedFractionHorizontalGap => {
                i32::from(self.skewed_fraction_horizontal_gap.value)
            }
            MathConstantId::SkewedFractionVerticalGap => {
                i32::from(self.skewed_fraction_vertical_gap.value)
            }
            MathConstantId::OverbarVerticalGap => i32::from(self.overbar_vertical_gap.value),
            MathConstantId::OverbarRuleThickness => i32::from(self.overbar_rule_thickness.value),
            MathConstantId::OverbarExtraAscender => i32::from(self.overbar_extra_ascender.value),
            MathConstantId::UnderbarVerticalGap => i32::from(self.underbar_vertical_gap.value),
            MathConstantId::UnderbarRuleThickness => i32::from(self.underbar_rule_thickness.value),
            MathConstantId::UnderbarExtraDescender => {
                i32::from(self.underbar_extra_descender.value)
            }
            MathConstantId::RadicalVerticalGap => i32::from(self.radical_vertical_gap.value),
            MathConstantId::RadicalDisplayStyleVerticalGap => {
                i32::from(self.radical_display_style_vertical_gap.value)
            }
            MathConstantId::RadicalRuleThickness => i32::from(self.radical_rule_thickness.value),
            MathConstantId::RadicalExtraAscender => i32::from(self.radical_extra_ascender.value),
            MathConstantId::RadicalKernBeforeDegree => {
                i32::from(self.radical_kern_before_degree.value)
            }
            MathConstantId::RadicalKernAfterDegree => {
                i32::from(self.radical_kern_after_degree.value)
            }
            MathConstantId::RadicalDegreeBottomRaisePercent => {
                i32::from(self.radical_degree_bottom_raise_percent)
            }
        }
    }

    /// Evaluate any of the 56 constants into CSS pixels (or fractional ratio `0.0..` for percentage fields).
    pub fn get_scaled(&self, id: MathConstantId, font_size_px: f64, units_per_em: u16) -> f64 {
        if id.is_percentage() {
            return f64::from(self.get_raw(id)) / 100.0;
        }
        let upm = f64::from(units_per_em.max(1));
        match id {
            MathConstantId::DelimitedSubFormulaMinHeight
            | MathConstantId::DisplayOperatorMinHeight => {
                f64::from(self.get_raw(id)) * (font_size_px / upm)
            }
            _ => {
                let rec = self.record_for_id(id);
                rec.map_or_else(
                    || f64::from(self.get_raw(id)) * (font_size_px / upm),
                    |r| r.to_px(font_size_px, units_per_em),
                )
            }
        }
    }

    fn record_for_id(&self, id: MathConstantId) -> Option<&MathValueRecord> {
        Some(match id {
            MathConstantId::MathLeading => &self.math_leading,
            MathConstantId::AxisHeight => &self.axis_height,
            MathConstantId::AccentBaseHeight => &self.accent_base_height,
            MathConstantId::FlattenedAccentBaseHeight => &self.flattened_accent_base_height,
            MathConstantId::SubscriptShiftDown => &self.subscript_shift_down,
            MathConstantId::SubscriptTopMax => &self.subscript_top_max,
            MathConstantId::SubscriptBaselineDropMin => &self.subscript_baseline_drop_min,
            MathConstantId::SuperscriptShiftUp => &self.superscript_shift_up,
            MathConstantId::SuperscriptShiftUpCramped => &self.superscript_shift_up_cramped,
            MathConstantId::SuperscriptBottomMin => &self.superscript_bottom_min,
            MathConstantId::SuperscriptBaselineDropMax => &self.superscript_baseline_drop_max,
            MathConstantId::SubSuperscriptGapMin => &self.sub_superscript_gap_min,
            MathConstantId::SuperscriptBottomMaxWithSubscript => {
                &self.superscript_bottom_max_with_subscript
            }
            MathConstantId::SpaceAfterScript => &self.space_after_script,
            MathConstantId::UpperLimitGapMin => &self.upper_limit_gap_min,
            MathConstantId::UpperLimitBaselineRiseMin => &self.upper_limit_baseline_rise_min,
            MathConstantId::LowerLimitGapMin => &self.lower_limit_gap_min,
            MathConstantId::LowerLimitBaselineDropMin => &self.lower_limit_baseline_drop_min,
            MathConstantId::StackTopShiftUp => &self.stack_top_shift_up,
            MathConstantId::StackTopDisplayStyleShiftUp => &self.stack_top_display_style_shift_up,
            MathConstantId::StackBottomShiftDown => &self.stack_bottom_shift_down,
            MathConstantId::StackBottomDisplayStyleShiftDown => {
                &self.stack_bottom_display_style_shift_down
            }
            MathConstantId::StackGapMin => &self.stack_gap_min,
            MathConstantId::StackDisplayStyleGapMin => &self.stack_display_style_gap_min,
            MathConstantId::StretchStackTopShiftUp => &self.stretch_stack_top_shift_up,
            MathConstantId::StretchStackBottomShiftDown => &self.stretch_stack_bottom_shift_down,
            MathConstantId::StretchStackGapAboveMin => &self.stretch_stack_gap_above_min,
            MathConstantId::StretchStackGapBelowMin => &self.stretch_stack_gap_below_min,
            MathConstantId::FractionNumeratorShiftUp => &self.fraction_numerator_shift_up,
            MathConstantId::FractionNumeratorDisplayStyleShiftUp => {
                &self.fraction_numerator_display_style_shift_up
            }
            MathConstantId::FractionDenominatorShiftDown => &self.fraction_denominator_shift_down,
            MathConstantId::FractionDenominatorDisplayStyleShiftDown => {
                &self.fraction_denominator_display_style_shift_down
            }
            MathConstantId::FractionNumeratorGapMin => &self.fraction_numerator_gap_min,
            MathConstantId::FractionNumDisplayStyleGapMin => {
                &self.fraction_num_display_style_gap_min
            }
            MathConstantId::FractionRuleThickness => &self.fraction_rule_thickness,
            MathConstantId::FractionDenominatorGapMin => &self.fraction_denominator_gap_min,
            MathConstantId::FractionDenomDisplayStyleGapMin => {
                &self.fraction_denom_display_style_gap_min
            }
            MathConstantId::SkewedFractionHorizontalGap => &self.skewed_fraction_horizontal_gap,
            MathConstantId::SkewedFractionVerticalGap => &self.skewed_fraction_vertical_gap,
            MathConstantId::OverbarVerticalGap => &self.overbar_vertical_gap,
            MathConstantId::OverbarRuleThickness => &self.overbar_rule_thickness,
            MathConstantId::OverbarExtraAscender => &self.overbar_extra_ascender,
            MathConstantId::UnderbarVerticalGap => &self.underbar_vertical_gap,
            MathConstantId::UnderbarRuleThickness => &self.underbar_rule_thickness,
            MathConstantId::UnderbarExtraDescender => &self.underbar_extra_descender,
            MathConstantId::RadicalVerticalGap => &self.radical_vertical_gap,
            MathConstantId::RadicalDisplayStyleVerticalGap => {
                &self.radical_display_style_vertical_gap
            }
            MathConstantId::RadicalRuleThickness => &self.radical_rule_thickness,
            MathConstantId::RadicalExtraAscender => &self.radical_extra_ascender,
            MathConstantId::RadicalKernBeforeDegree => &self.radical_kern_before_degree,
            MathConstantId::RadicalKernAfterDegree => &self.radical_kern_after_degree,
            MathConstantId::ScriptPercentScaleDown
            | MathConstantId::ScriptScriptPercentScaleDown
            | MathConstantId::DelimitedSubFormulaMinHeight
            | MathConstantId::DisplayOperatorMinHeight
            | MathConstantId::RadicalDegreeBottomRaisePercent => return None,
        })
    }

    /// Return the 51 `MathValueRecord` references in exact binary OpenType order.
    fn all_value_records(&self) -> [&MathValueRecord; 51] {
        [
            &self.math_leading,
            &self.axis_height,
            &self.accent_base_height,
            &self.flattened_accent_base_height,
            &self.subscript_shift_down,
            &self.subscript_top_max,
            &self.subscript_baseline_drop_min,
            &self.superscript_shift_up,
            &self.superscript_shift_up_cramped,
            &self.superscript_bottom_min,
            &self.superscript_baseline_drop_max,
            &self.sub_superscript_gap_min,
            &self.superscript_bottom_max_with_subscript,
            &self.space_after_script,
            &self.upper_limit_gap_min,
            &self.upper_limit_baseline_rise_min,
            &self.lower_limit_gap_min,
            &self.lower_limit_baseline_drop_min,
            &self.stack_top_shift_up,
            &self.stack_top_display_style_shift_up,
            &self.stack_bottom_shift_down,
            &self.stack_bottom_display_style_shift_down,
            &self.stack_gap_min,
            &self.stack_display_style_gap_min,
            &self.stretch_stack_top_shift_up,
            &self.stretch_stack_bottom_shift_down,
            &self.stretch_stack_gap_above_min,
            &self.stretch_stack_gap_below_min,
            &self.fraction_numerator_shift_up,
            &self.fraction_numerator_display_style_shift_up,
            &self.fraction_denominator_shift_down,
            &self.fraction_denominator_display_style_shift_down,
            &self.fraction_numerator_gap_min,
            &self.fraction_num_display_style_gap_min,
            &self.fraction_rule_thickness,
            &self.fraction_denominator_gap_min,
            &self.fraction_denom_display_style_gap_min,
            &self.skewed_fraction_horizontal_gap,
            &self.skewed_fraction_vertical_gap,
            &self.overbar_vertical_gap,
            &self.overbar_rule_thickness,
            &self.overbar_extra_ascender,
            &self.underbar_vertical_gap,
            &self.underbar_rule_thickness,
            &self.underbar_extra_descender,
            &self.radical_vertical_gap,
            &self.radical_display_style_vertical_gap,
            &self.radical_rule_thickness,
            &self.radical_extra_ascender,
            &self.radical_kern_before_degree,
            &self.radical_kern_after_degree,
        ]
    }

    /// Resolve all 56 constants into CSS pixel dimensions for `font_size_px` and `units_per_em`.
    pub fn scale_to_px(&self, font_size_px: f64, units_per_em: u16) -> ScaledMathConstants {
        let px = |r: &MathValueRecord| r.to_px(font_size_px, units_per_em);
        let upm = f64::from(units_per_em.max(1));
        let u = |v: u16| f64::from(v) * (font_size_px / upm);
        ScaledMathConstants {
            font_size_px,
            units_per_em: units_per_em.max(1),
            script_scale: f64::from(self.script_percent_scale_down) / 100.0,
            script_script_scale: f64::from(self.script_script_percent_scale_down) / 100.0,
            delimited_sub_formula_min_height: u(self.delimited_sub_formula_min_height),
            display_operator_min_height: u(self.display_operator_min_height),
            math_leading: px(&self.math_leading),
            axis_height: px(&self.axis_height),
            accent_base_height: px(&self.accent_base_height),
            flattened_accent_base_height: px(&self.flattened_accent_base_height),
            subscript_shift_down: px(&self.subscript_shift_down),
            subscript_top_max: px(&self.subscript_top_max),
            subscript_baseline_drop_min: px(&self.subscript_baseline_drop_min),
            superscript_shift_up: px(&self.superscript_shift_up),
            superscript_shift_up_cramped: px(&self.superscript_shift_up_cramped),
            superscript_bottom_min: px(&self.superscript_bottom_min),
            superscript_baseline_drop_max: px(&self.superscript_baseline_drop_max),
            sub_superscript_gap_min: px(&self.sub_superscript_gap_min),
            superscript_bottom_max_with_subscript: px(&self.superscript_bottom_max_with_subscript),
            space_after_script: px(&self.space_after_script),
            upper_limit_gap_min: px(&self.upper_limit_gap_min),
            upper_limit_baseline_rise_min: px(&self.upper_limit_baseline_rise_min),
            lower_limit_gap_min: px(&self.lower_limit_gap_min),
            lower_limit_baseline_drop_min: px(&self.lower_limit_baseline_drop_min),
            stack_top_shift_up: px(&self.stack_top_shift_up),
            stack_top_display_style_shift_up: px(&self.stack_top_display_style_shift_up),
            stack_bottom_shift_down: px(&self.stack_bottom_shift_down),
            stack_bottom_display_style_shift_down: px(&self.stack_bottom_display_style_shift_down),
            stack_gap_min: px(&self.stack_gap_min),
            stack_display_style_gap_min: px(&self.stack_display_style_gap_min),
            stretch_stack_top_shift_up: px(&self.stretch_stack_top_shift_up),
            stretch_stack_bottom_shift_down: px(&self.stretch_stack_bottom_shift_down),
            stretch_stack_gap_above_min: px(&self.stretch_stack_gap_above_min),
            stretch_stack_gap_below_min: px(&self.stretch_stack_gap_below_min),
            fraction_numerator_shift_up: px(&self.fraction_numerator_shift_up),
            fraction_numerator_display_style_shift_up: px(
                &self.fraction_numerator_display_style_shift_up
            ),
            fraction_denominator_shift_down: px(&self.fraction_denominator_shift_down),
            fraction_denominator_display_style_shift_down: px(
                &self.fraction_denominator_display_style_shift_down
            ),
            fraction_numerator_gap_min: px(&self.fraction_numerator_gap_min),
            fraction_num_display_style_gap_min: px(&self.fraction_num_display_style_gap_min),
            fraction_rule_thickness: px(&self.fraction_rule_thickness),
            fraction_denominator_gap_min: px(&self.fraction_denominator_gap_min),
            fraction_denom_display_style_gap_min: px(&self.fraction_denom_display_style_gap_min),
            skewed_fraction_horizontal_gap: px(&self.skewed_fraction_horizontal_gap),
            skewed_fraction_vertical_gap: px(&self.skewed_fraction_vertical_gap),
            overbar_vertical_gap: px(&self.overbar_vertical_gap),
            overbar_rule_thickness: px(&self.overbar_rule_thickness),
            overbar_extra_ascender: px(&self.overbar_extra_ascender),
            underbar_vertical_gap: px(&self.underbar_vertical_gap),
            underbar_rule_thickness: px(&self.underbar_rule_thickness),
            underbar_extra_descender: px(&self.underbar_extra_descender),
            radical_vertical_gap: px(&self.radical_vertical_gap),
            radical_display_style_vertical_gap: px(&self.radical_display_style_vertical_gap),
            radical_rule_thickness: px(&self.radical_rule_thickness),
            radical_extra_ascender: px(&self.radical_extra_ascender),
            radical_kern_before_degree: px(&self.radical_kern_before_degree),
            radical_kern_after_degree: px(&self.radical_kern_after_degree),
            radical_degree_bottom_raise_ratio: f64::from(self.radical_degree_bottom_raise_percent)
                / 100.0,
        }
    }

    fn parse(data: &[u8], offset: usize) -> MathResult<Self> {
        let mut r = BeReader::new(data, offset, "MathConstants")?;
        if r.remaining() < MATH_CONSTANTS_BODY_LEN {
            return Err(MathTableError::Truncated {
                context: "MathConstants",
                offset,
                needed: MATH_CONSTANTS_BODY_LEN,
                available: r.remaining(),
            });
        }
        let script_percent_scale_down = r.read_i16("MathConstants.scriptPercentScaleDown")?;
        let script_script_percent_scale_down =
            r.read_i16("MathConstants.scriptScriptPercentScaleDown")?;
        let delimited_sub_formula_min_height =
            r.read_u16("MathConstants.delimitedSubFormulaMinHeight")?;
        let display_operator_min_height = r.read_u16("MathConstants.displayOperatorMinHeight")?;

        let math_leading = r.read_math_value(offset, "MathConstants.mathLeading")?;
        let axis_height = r.read_math_value(offset, "MathConstants.axisHeight")?;
        let accent_base_height = r.read_math_value(offset, "MathConstants.accentBaseHeight")?;
        let flattened_accent_base_height =
            r.read_math_value(offset, "MathConstants.flattenedAccentBaseHeight")?;

        let subscript_shift_down = r.read_math_value(offset, "MathConstants.subscriptShiftDown")?;
        let subscript_top_max = r.read_math_value(offset, "MathConstants.subscriptTopMax")?;
        let subscript_baseline_drop_min =
            r.read_math_value(offset, "MathConstants.subscriptBaselineDropMin")?;
        let superscript_shift_up = r.read_math_value(offset, "MathConstants.superscriptShiftUp")?;
        let superscript_shift_up_cramped =
            r.read_math_value(offset, "MathConstants.superscriptShiftUpCramped")?;
        let superscript_bottom_min =
            r.read_math_value(offset, "MathConstants.superscriptBottomMin")?;
        let superscript_baseline_drop_max =
            r.read_math_value(offset, "MathConstants.superscriptBaselineDropMax")?;
        let sub_superscript_gap_min =
            r.read_math_value(offset, "MathConstants.subSuperscriptGapMin")?;
        let superscript_bottom_max_with_subscript =
            r.read_math_value(offset, "MathConstants.superscriptBottomMaxWithSubscript")?;
        let space_after_script = r.read_math_value(offset, "MathConstants.spaceAfterScript")?;

        let upper_limit_gap_min = r.read_math_value(offset, "MathConstants.upperLimitGapMin")?;
        let upper_limit_baseline_rise_min =
            r.read_math_value(offset, "MathConstants.upperLimitBaselineRiseMin")?;
        let lower_limit_gap_min = r.read_math_value(offset, "MathConstants.lowerLimitGapMin")?;
        let lower_limit_baseline_drop_min =
            r.read_math_value(offset, "MathConstants.lowerLimitBaselineDropMin")?;

        let stack_top_shift_up = r.read_math_value(offset, "MathConstants.stackTopShiftUp")?;
        let stack_top_display_style_shift_up =
            r.read_math_value(offset, "MathConstants.stackTopDisplayStyleShiftUp")?;
        let stack_bottom_shift_down =
            r.read_math_value(offset, "MathConstants.stackBottomShiftDown")?;
        let stack_bottom_display_style_shift_down =
            r.read_math_value(offset, "MathConstants.stackBottomDisplayStyleShiftDown")?;
        let stack_gap_min = r.read_math_value(offset, "MathConstants.stackGapMin")?;
        let stack_display_style_gap_min =
            r.read_math_value(offset, "MathConstants.stackDisplayStyleGapMin")?;

        let stretch_stack_top_shift_up =
            r.read_math_value(offset, "MathConstants.stretchStackTopShiftUp")?;
        let stretch_stack_bottom_shift_down =
            r.read_math_value(offset, "MathConstants.stretchStackBottomShiftDown")?;
        let stretch_stack_gap_above_min =
            r.read_math_value(offset, "MathConstants.stretchStackGapAboveMin")?;
        let stretch_stack_gap_below_min =
            r.read_math_value(offset, "MathConstants.stretchStackGapBelowMin")?;

        let fraction_numerator_shift_up =
            r.read_math_value(offset, "MathConstants.fractionNumeratorShiftUp")?;
        let fraction_numerator_display_style_shift_up =
            r.read_math_value(offset, "MathConstants.fractionNumeratorDisplayStyleShiftUp")?;
        let fraction_denominator_shift_down =
            r.read_math_value(offset, "MathConstants.fractionDenominatorShiftDown")?;
        let fraction_denominator_display_style_shift_down = r.read_math_value(
            offset,
            "MathConstants.fractionDenominatorDisplayStyleShiftDown",
        )?;
        let fraction_numerator_gap_min =
            r.read_math_value(offset, "MathConstants.fractionNumeratorGapMin")?;
        let fraction_num_display_style_gap_min =
            r.read_math_value(offset, "MathConstants.fractionNumDisplayStyleGapMin")?;
        let fraction_rule_thickness =
            r.read_math_value(offset, "MathConstants.fractionRuleThickness")?;
        let fraction_denominator_gap_min =
            r.read_math_value(offset, "MathConstants.fractionDenominatorGapMin")?;
        let fraction_denom_display_style_gap_min =
            r.read_math_value(offset, "MathConstants.fractionDenomDisplayStyleGapMin")?;
        let skewed_fraction_horizontal_gap =
            r.read_math_value(offset, "MathConstants.skewedFractionHorizontalGap")?;
        let skewed_fraction_vertical_gap =
            r.read_math_value(offset, "MathConstants.skewedFractionVerticalGap")?;

        let overbar_vertical_gap = r.read_math_value(offset, "MathConstants.overbarVerticalGap")?;
        let overbar_rule_thickness =
            r.read_math_value(offset, "MathConstants.overbarRuleThickness")?;
        let overbar_extra_ascender =
            r.read_math_value(offset, "MathConstants.overbarExtraAscender")?;
        let underbar_vertical_gap =
            r.read_math_value(offset, "MathConstants.underbarVerticalGap")?;
        let underbar_rule_thickness =
            r.read_math_value(offset, "MathConstants.underbarRuleThickness")?;
        let underbar_extra_descender =
            r.read_math_value(offset, "MathConstants.underbarExtraDescender")?;

        let radical_vertical_gap = r.read_math_value(offset, "MathConstants.radicalVerticalGap")?;
        let radical_display_style_vertical_gap =
            r.read_math_value(offset, "MathConstants.radicalDisplayStyleVerticalGap")?;
        let radical_rule_thickness =
            r.read_math_value(offset, "MathConstants.radicalRuleThickness")?;
        let radical_extra_ascender =
            r.read_math_value(offset, "MathConstants.radicalExtraAscender")?;
        let radical_kern_before_degree =
            r.read_math_value(offset, "MathConstants.radicalKernBeforeDegree")?;
        let radical_kern_after_degree =
            r.read_math_value(offset, "MathConstants.radicalKernAfterDegree")?;
        let radical_degree_bottom_raise_percent =
            r.read_i16("MathConstants.radicalDegreeBottomRaisePercent")?;

        Ok(Self {
            script_percent_scale_down,
            script_script_percent_scale_down,
            delimited_sub_formula_min_height,
            display_operator_min_height,
            math_leading,
            axis_height,
            accent_base_height,
            flattened_accent_base_height,
            subscript_shift_down,
            subscript_top_max,
            subscript_baseline_drop_min,
            superscript_shift_up,
            superscript_shift_up_cramped,
            superscript_bottom_min,
            superscript_baseline_drop_max,
            sub_superscript_gap_min,
            superscript_bottom_max_with_subscript,
            space_after_script,
            upper_limit_gap_min,
            upper_limit_baseline_rise_min,
            lower_limit_gap_min,
            lower_limit_baseline_drop_min,
            stack_top_shift_up,
            stack_top_display_style_shift_up,
            stack_bottom_shift_down,
            stack_bottom_display_style_shift_down,
            stack_gap_min,
            stack_display_style_gap_min,
            stretch_stack_top_shift_up,
            stretch_stack_bottom_shift_down,
            stretch_stack_gap_above_min,
            stretch_stack_gap_below_min,
            fraction_numerator_shift_up,
            fraction_numerator_display_style_shift_up,
            fraction_denominator_shift_down,
            fraction_denominator_display_style_shift_down,
            fraction_numerator_gap_min,
            fraction_num_display_style_gap_min,
            fraction_rule_thickness,
            fraction_denominator_gap_min,
            fraction_denom_display_style_gap_min,
            skewed_fraction_horizontal_gap,
            skewed_fraction_vertical_gap,
            overbar_vertical_gap,
            overbar_rule_thickness,
            overbar_extra_ascender,
            underbar_vertical_gap,
            underbar_rule_thickness,
            underbar_extra_descender,
            radical_vertical_gap,
            radical_display_style_vertical_gap,
            radical_rule_thickness,
            radical_extra_ascender,
            radical_kern_before_degree,
            radical_kern_after_degree,
            radical_degree_bottom_raise_percent,
        })
    }

    fn write_to(&self, writer: &mut BeWriter) -> MathResult<()> {
        let base = writer.len();
        writer.write_i16(self.script_percent_scale_down);
        writer.write_i16(self.script_script_percent_scale_down);
        writer.write_u16(self.delimited_sub_formula_min_height);
        writer.write_u16(self.display_operator_min_height);

        let mut pending_devices: Vec<(usize, &MathDeviceTable)> = Vec::new();
        for rec in self.all_value_records() {
            writer.write_i16(rec.value);
            let slot = writer.reserve_offset16();
            if let Some(dt) = &rec.device_table {
                pending_devices.push((slot, dt));
            }
        }
        writer.write_i16(self.radical_degree_bottom_raise_percent);

        for (slot, dt) in pending_devices {
            let target = writer.len();
            writer.patch_offset16(slot, base, target, "MathConstants.deviceTable")?;
            dt.write_to(writer);
        }
        Ok(())
    }
}

/// All 56 OpenType `MATH` constants pre-resolved into CSS pixel dimensions for fast rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct ScaledMathConstants {
    pub font_size_px: f64,
    pub units_per_em: u16,
    pub script_scale: f64,
    pub script_script_scale: f64,
    pub delimited_sub_formula_min_height: f64,
    pub display_operator_min_height: f64,
    pub math_leading: f64,
    pub axis_height: f64,
    pub accent_base_height: f64,
    pub flattened_accent_base_height: f64,
    pub subscript_shift_down: f64,
    pub subscript_top_max: f64,
    pub subscript_baseline_drop_min: f64,
    pub superscript_shift_up: f64,
    pub superscript_shift_up_cramped: f64,
    pub superscript_bottom_min: f64,
    pub superscript_baseline_drop_max: f64,
    pub sub_superscript_gap_min: f64,
    pub superscript_bottom_max_with_subscript: f64,
    pub space_after_script: f64,
    pub upper_limit_gap_min: f64,
    pub upper_limit_baseline_rise_min: f64,
    pub lower_limit_gap_min: f64,
    pub lower_limit_baseline_drop_min: f64,
    pub stack_top_shift_up: f64,
    pub stack_top_display_style_shift_up: f64,
    pub stack_bottom_shift_down: f64,
    pub stack_bottom_display_style_shift_down: f64,
    pub stack_gap_min: f64,
    pub stack_display_style_gap_min: f64,
    pub stretch_stack_top_shift_up: f64,
    pub stretch_stack_bottom_shift_down: f64,
    pub stretch_stack_gap_above_min: f64,
    pub stretch_stack_gap_below_min: f64,
    pub fraction_numerator_shift_up: f64,
    pub fraction_numerator_display_style_shift_up: f64,
    pub fraction_denominator_shift_down: f64,
    pub fraction_denominator_display_style_shift_down: f64,
    pub fraction_numerator_gap_min: f64,
    pub fraction_num_display_style_gap_min: f64,
    pub fraction_rule_thickness: f64,
    pub fraction_denominator_gap_min: f64,
    pub fraction_denom_display_style_gap_min: f64,
    pub skewed_fraction_horizontal_gap: f64,
    pub skewed_fraction_vertical_gap: f64,
    pub overbar_vertical_gap: f64,
    pub overbar_rule_thickness: f64,
    pub overbar_extra_ascender: f64,
    pub underbar_vertical_gap: f64,
    pub underbar_rule_thickness: f64,
    pub underbar_extra_descender: f64,
    pub radical_vertical_gap: f64,
    pub radical_display_style_vertical_gap: f64,
    pub radical_rule_thickness: f64,
    pub radical_extra_ascender: f64,
    pub radical_kern_before_degree: f64,
    pub radical_kern_after_degree: f64,
    pub radical_degree_bottom_raise_ratio: f64,
}

// ---------------------------------------------------------------------------
// MathGlyphInfo & 4-Corner Staircase MathKern
// ---------------------------------------------------------------------------

/// Four corners of a math glyph bounding box that can carry staircase cut-in kerning tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaircaseCorner {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

impl StaircaseCorner {
    /// All four corners in canonical OpenType `MathKernInfoRecord` field order.
    pub const ALL: [Self; 4] = [
        Self::TopRight,
        Self::TopLeft,
        Self::BottomRight,
        Self::BottomLeft,
    ];
}

/// OpenType `MathKern` staircase cut-in kerning table.
///
/// Invariant: `kern_values.len() == correction_heights.len() + 1`.
/// `correction_heights` must be monotonically non-decreasing in FUnits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathKernStaircase {
    pub correction_heights: Vec<MathValueRecord>,
    pub kern_values: Vec<MathValueRecord>,
}

impl MathKernStaircase {
    /// Construct and validate a staircase kerning table from plain FUnit arrays.
    pub fn from_funits(heights: &[i16], kerns: &[i16]) -> MathResult<Self> {
        if kerns.len() != heights.len() + 1 {
            return Err(MathTableError::InvalidStaircaseLength {
                heights: heights.len(),
                kerns: kerns.len(),
            });
        }
        Ok(Self {
            correction_heights: heights.iter().copied().map(MathValueRecord::new).collect(),
            kern_values: kerns.iter().copied().map(MathValueRecord::new).collect(),
        })
    }

    /// Construct a constant (0-step) kerning staircase applying `kern_funits` at every height.
    pub fn constant(kern_funits: i16) -> Self {
        Self {
            correction_heights: Vec::new(),
            kern_values: vec![MathValueRecord::new(kern_funits)],
        }
    }

    /// Evaluate the OpenType `MathKern` step function at vertical coordinate `height_funits`.
    ///
    /// Per the OpenType `MATH` spec:
    /// - For `i` in `0..n`, if `height < correction_heights[i]`, returns `kern_values[i]`.
    /// - Otherwise returns `kern_values[n]`.
    pub fn evaluate_funits(&self, height_funits: i32) -> i16 {
        if self.kern_values.is_empty() {
            return 0;
        }
        for (i, h) in self.correction_heights.iter().enumerate() {
            if height_funits < i32::from(h.value) {
                return self.kern_values.get(i).map_or(0, |k| k.value);
            }
        }
        self.kern_values.last().map_or(0, |k| k.value)
    }

    /// Evaluate the staircase kern in CSS pixels at vertical coordinate `height_px`.
    pub fn evaluate_px(&self, height_px: f64, font_size_px: f64, units_per_em: u16) -> f64 {
        if self.kern_values.is_empty() || font_size_px <= 0.0 {
            return 0.0;
        }
        let upm = f64::from(units_per_em.max(1));
        let h_funits = (height_px * upm / font_size_px).round() as i32;
        for (i, h) in self.correction_heights.iter().enumerate() {
            if h_funits < i32::from(h.value) {
                return self
                    .kern_values
                    .get(i)
                    .map_or(0.0, |k| k.to_px(font_size_px, units_per_em));
            }
        }
        self.kern_values
            .last()
            .map_or(0.0, |k| k.to_px(font_size_px, units_per_em))
    }

    fn parse(data: &[u8], offset: usize) -> MathResult<Self> {
        let mut r = BeReader::new(data, offset, "MathKern")?;
        let height_count = usize::from(r.read_u16("MathKern.heightCount")?);
        let mut correction_heights = Vec::with_capacity(height_count);
        for _ in 0..height_count {
            correction_heights.push(r.read_math_value(offset, "MathKern.correctionHeight")?);
        }
        let mut kern_values = Vec::with_capacity(height_count + 1);
        for _ in 0..=height_count {
            kern_values.push(r.read_math_value(offset, "MathKern.kernValue")?);
        }
        Ok(Self {
            correction_heights,
            kern_values,
        })
    }

    fn write_to(&self, writer: &mut BeWriter) -> MathResult<()> {
        if self.kern_values.len() != self.correction_heights.len() + 1 {
            return Err(MathTableError::InvalidStaircaseLength {
                heights: self.correction_heights.len(),
                kerns: self.kern_values.len(),
            });
        }
        let base = writer.len();
        writer.write_u16(self.correction_heights.len() as u16);
        let mut pending_devices: Vec<(usize, &MathDeviceTable)> = Vec::new();
        for rec in &self.correction_heights {
            writer.write_i16(rec.value);
            let slot = writer.reserve_offset16();
            if let Some(dt) = &rec.device_table {
                pending_devices.push((slot, dt));
            }
        }
        for rec in &self.kern_values {
            writer.write_i16(rec.value);
            let slot = writer.reserve_offset16();
            if let Some(dt) = &rec.device_table {
                pending_devices.push((slot, dt));
            }
        }
        for (slot, dt) in pending_devices {
            let target = writer.len();
            writer.patch_offset16(slot, base, target, "MathKern.deviceTable")?;
            dt.write_to(writer);
        }
        Ok(())
    }
}

/// Four-corner cut-in kerning record for a single math glyph (`MathKernInfoRecord`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MathKernCorners {
    pub top_right: Option<MathKernStaircase>,
    pub top_left: Option<MathKernStaircase>,
    pub bottom_right: Option<MathKernStaircase>,
    pub bottom_left: Option<MathKernStaircase>,
}

impl MathKernCorners {
    /// Fetch the staircase table for a specific [`StaircaseCorner`].
    pub fn corner(&self, corner: StaircaseCorner) -> Option<&MathKernStaircase> {
        match corner {
            StaircaseCorner::TopRight => self.top_right.as_ref(),
            StaircaseCorner::TopLeft => self.top_left.as_ref(),
            StaircaseCorner::BottomRight => self.bottom_right.as_ref(),
            StaircaseCorner::BottomLeft => self.bottom_left.as_ref(),
        }
    }

    /// Evaluate the kerning value at `corner` and `height_funits` (`0` if absent).
    pub fn evaluate_corner_funits(&self, corner: StaircaseCorner, height_funits: i32) -> i16 {
        self.corner(corner)
            .map_or(0, |s| s.evaluate_funits(height_funits))
    }

    /// Returns `true` if all four corners are absent.
    pub fn is_empty(&self) -> bool {
        self.top_right.is_none()
            && self.top_left.is_none()
            && self.bottom_right.is_none()
            && self.bottom_left.is_none()
    }
}

/// Parsed OpenType `MathGlyphInfo` subtable containing italic corrections, top accent
/// attachments, extended shape flags, and 4-corner staircase kerning tables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenTypeMathGlyphInfo {
    /// Glyph ID -> italic correction (`MathItalicsCorrectionInfo`).
    pub italics_correction: BTreeMap<u16, MathValueRecord>,
    /// Glyph ID -> top accent horizontal attachment coordinate (`MathTopAccentAttachment`).
    pub top_accent_attachment: BTreeMap<u16, MathValueRecord>,
    /// Set of glyph IDs flagged as extended shapes (`ExtendedShapeCoverage`).
    pub extended_shapes: BTreeSet<u16>,
    /// Glyph ID -> 4-corner staircase cut-in kerning record (`MathKernInfo`).
    pub kern_info: BTreeMap<u16, MathKernCorners>,
}

impl OpenTypeMathGlyphInfo {
    /// Look up italic correction in FUnits for `glyph_id` (0 if absent).
    pub fn italic_correction_funits(&self, glyph_id: u16) -> i16 {
        self.italics_correction
            .get(&glyph_id)
            .map_or(0, |r| r.value)
    }

    /// Look up italic correction in CSS pixels for `glyph_id`.
    pub fn italic_correction_px(&self, glyph_id: u16, font_size_px: f64, units_per_em: u16) -> f64 {
        self.italics_correction
            .get(&glyph_id)
            .map_or(0.0, |r| r.to_px(font_size_px, units_per_em))
    }

    /// Look up top accent horizontal attachment in FUnits for `glyph_id`.
    pub fn top_accent_attachment_funits(&self, glyph_id: u16) -> Option<i16> {
        self.top_accent_attachment.get(&glyph_id).map(|r| r.value)
    }

    /// Returns `true` if `glyph_id` is listed in `ExtendedShapeCoverage`.
    pub fn is_extended_shape(&self, glyph_id: u16) -> bool {
        self.extended_shapes.contains(&glyph_id)
    }

    /// Evaluate the OpenType `MATH` staircase cut-in kerning between a `base_glyph` and
    /// an attached superscript or subscript `script_glyph`.
    ///
    /// Implements the OpenType spec two-height evaluation rule:
    /// - For a right superscript: evaluates `base.TopRight` and `script.BottomLeft` at both
    ///   `script_bottom_y` (in base coordinates) and `base_top_y` (in script coordinates),
    ///   taking the minimum (most conservative / non-overlapping) combined kern.
    /// - For a right subscript: evaluates `base.BottomRight` and `script.TopLeft` at both
    ///   `script_top_y` and `base_bottom_y`, taking the minimum combined kern.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_script_cut_in_funits(
        &self,
        base_glyph: u16,
        script_glyph: u16,
        is_superscript: bool,
        base_edge_y_funits: i32,
        script_edge_y_funits: i32,
        script_shift_y_funits: i32,
    ) -> i16 {
        let (base_corner, script_corner) = if is_superscript {
            (StaircaseCorner::TopRight, StaircaseCorner::BottomLeft)
        } else {
            (StaircaseCorner::BottomRight, StaircaseCorner::TopLeft)
        };

        let base_kern = |h: i32| -> i32 {
            self.kern_info
                .get(&base_glyph)
                .map_or(0, |k| i32::from(k.evaluate_corner_funits(base_corner, h)))
        };
        let script_kern = |h: i32| -> i32 {
            self.kern_info
                .get(&script_glyph)
                .map_or(0, |k| i32::from(k.evaluate_corner_funits(script_corner, h)))
        };

        // Check at two vertical heights: (1) script's inner corner height in base coords,
        // and (2) base's outer corner height in script coords.
        let h1_base = script_edge_y_funits + script_shift_y_funits;
        let h1_script = script_edge_y_funits;
        let k1 = base_kern(h1_base) + script_kern(h1_script);

        let h2_base = base_edge_y_funits;
        let h2_script = base_edge_y_funits - script_shift_y_funits;
        let k2 = base_kern(h2_base) + script_kern(h2_script);

        k1.min(k2).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    }

    fn parse(data: &[u8], offset: usize) -> MathResult<Self> {
        let mut r = BeReader::new(data, offset, "MathGlyphInfo")?;
        let italics_off = r.read_u16("MathGlyphInfo.mathItalicsCorrectionInfoOffset")?;
        let accent_off = r.read_u16("MathGlyphInfo.mathTopAccentAttachmentOffset")?;
        let ext_off = r.read_u16("MathGlyphInfo.extendedShapeCoverageOffset")?;
        let kern_off = r.read_u16("MathGlyphInfo.mathKernInfoOffset")?;

        let italics_correction = if italics_off != 0 {
            parse_glyph_value_map(
                data,
                offset + usize::from(italics_off),
                "MathItalicsCorrectionInfo",
            )?
        } else {
            BTreeMap::new()
        };

        let top_accent_attachment = if accent_off != 0 {
            parse_glyph_value_map(
                data,
                offset + usize::from(accent_off),
                "MathTopAccentAttachment",
            )?
        } else {
            BTreeMap::new()
        };

        let extended_shapes = if ext_off != 0 {
            parse_coverage_table(data, offset + usize::from(ext_off))?
                .into_iter()
                .collect()
        } else {
            BTreeSet::new()
        };

        let kern_info = if kern_off != 0 {
            parse_math_kern_info(data, offset + usize::from(kern_off))?
        } else {
            BTreeMap::new()
        };

        Ok(Self {
            italics_correction,
            top_accent_attachment,
            extended_shapes,
            kern_info,
        })
    }

    fn write_to(&self, writer: &mut BeWriter) -> MathResult<()> {
        let base = writer.len();
        let slot_italics = writer.reserve_offset16();
        let slot_accent = writer.reserve_offset16();
        let slot_ext = writer.reserve_offset16();
        let slot_kern = writer.reserve_offset16();

        if !self.italics_correction.is_empty() {
            let target = writer.len();
            writer.patch_offset16(slot_italics, base, target, "MathGlyphInfo.italics")?;
            write_glyph_value_map(writer, &self.italics_correction)?;
        }
        if !self.top_accent_attachment.is_empty() {
            let target = writer.len();
            writer.patch_offset16(slot_accent, base, target, "MathGlyphInfo.topAccent")?;
            write_glyph_value_map(writer, &self.top_accent_attachment)?;
        }
        if !self.extended_shapes.is_empty() {
            let target = writer.len();
            writer.patch_offset16(slot_ext, base, target, "MathGlyphInfo.extendedShapes")?;
            let glyphs: Vec<u16> = self.extended_shapes.iter().copied().collect();
            write_coverage_table(writer, &glyphs, false);
        }
        if !self.kern_info.is_empty() {
            let target = writer.len();
            writer.patch_offset16(slot_kern, base, target, "MathGlyphInfo.mathKernInfo")?;
            write_math_kern_info(writer, &self.kern_info)?;
        }
        Ok(())
    }
}

fn parse_glyph_value_map(
    data: &[u8],
    offset: usize,
    context: &'static str,
) -> MathResult<BTreeMap<u16, MathValueRecord>> {
    let mut r = BeReader::new(data, offset, context)?;
    let cov_off = r.read_u16(context)?;
    let count = usize::from(r.read_u16(context)?);
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        records.push(r.read_math_value(offset, context)?);
    }
    let glyphs = if cov_off != 0 {
        parse_coverage_table(data, offset + usize::from(cov_off))?
    } else {
        Vec::new()
    };
    let mut map = BTreeMap::new();
    for (gid, rec) in glyphs.into_iter().zip(records) {
        map.insert(gid, rec);
    }
    Ok(map)
}

fn write_glyph_value_map(
    writer: &mut BeWriter,
    map: &BTreeMap<u16, MathValueRecord>,
) -> MathResult<()> {
    let base = writer.len();
    let cov_slot = writer.reserve_offset16();
    writer.write_u16(map.len() as u16);

    let mut glyphs = Vec::with_capacity(map.len());
    let mut pending_devices: Vec<(usize, &MathDeviceTable)> = Vec::new();
    for (&gid, rec) in map {
        glyphs.push(gid);
        writer.write_i16(rec.value);
        let slot = writer.reserve_offset16();
        if let Some(dt) = &rec.device_table {
            pending_devices.push((slot, dt));
        }
    }

    let cov_target = writer.len();
    writer.patch_offset16(cov_slot, base, cov_target, "GlyphValueMap.coverage")?;
    write_coverage_table(writer, &glyphs, false);

    for (slot, dt) in pending_devices {
        let target = writer.len();
        writer.patch_offset16(slot, base, target, "GlyphValueMap.deviceTable")?;
        dt.write_to(writer);
    }
    Ok(())
}

fn parse_math_kern_info(data: &[u8], offset: usize) -> MathResult<BTreeMap<u16, MathKernCorners>> {
    let mut r = BeReader::new(data, offset, "MathKernInfo")?;
    let cov_off = r.read_u16("MathKernInfo.mathKernCoverageOffset")?;
    let count = usize::from(r.read_u16("MathKernInfo.mathKernCount")?);

    let mut raw_records = Vec::with_capacity(count);
    for _ in 0..count {
        let tr = r.read_u16("MathKernInfoRecord.topRight")?;
        let tl = r.read_u16("MathKernInfoRecord.topLeft")?;
        let br = r.read_u16("MathKernInfoRecord.bottomRight")?;
        let bl = r.read_u16("MathKernInfoRecord.bottomLeft")?;
        raw_records.push([tr, tl, br, bl]);
    }

    let glyphs = if cov_off != 0 {
        parse_coverage_table(data, offset + usize::from(cov_off))?
    } else {
        Vec::new()
    };

    let mut map = BTreeMap::new();
    for (gid, [tr, tl, br, bl]) in glyphs.into_iter().zip(raw_records) {
        let parse_opt = |rel: u16| -> MathResult<Option<MathKernStaircase>> {
            if rel == 0 {
                Ok(None)
            } else {
                Ok(Some(MathKernStaircase::parse(
                    data,
                    offset + usize::from(rel),
                )?))
            }
        };
        map.insert(
            gid,
            MathKernCorners {
                top_right: parse_opt(tr)?,
                top_left: parse_opt(tl)?,
                bottom_right: parse_opt(br)?,
                bottom_left: parse_opt(bl)?,
            },
        );
    }
    Ok(map)
}

fn write_math_kern_info(
    writer: &mut BeWriter,
    map: &BTreeMap<u16, MathKernCorners>,
) -> MathResult<()> {
    let base = writer.len();
    let cov_slot = writer.reserve_offset16();
    writer.write_u16(map.len() as u16);

    let mut glyphs = Vec::with_capacity(map.len());
    let mut pending_kerns: Vec<(usize, &MathKernStaircase)> = Vec::new();
    for (&gid, corners) in map {
        glyphs.push(gid);
        for corner in StaircaseCorner::ALL {
            let slot = writer.reserve_offset16();
            if let Some(st) = corners.corner(corner) {
                pending_kerns.push((slot, st));
            }
        }
    }

    let cov_target = writer.len();
    writer.patch_offset16(cov_slot, base, cov_target, "MathKernInfo.coverage")?;
    write_coverage_table(writer, &glyphs, false);

    for (slot, st) in pending_kerns {
        let target = writer.len();
        writer.patch_offset16(slot, base, target, "MathKernInfo.staircase")?;
        st.write_to(writer)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// MathVariants, GlyphConstruction & GlyphAssembly
// ---------------------------------------------------------------------------

/// Single pre-designed optical size variant record (`MathGlyphVariantRecord`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MathVariantRecord {
    pub variant_glyph: u16,
    pub advance_measurement: u16,
}

/// Single part record inside an OpenType [`MathGlyphAssembly`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MathGlyphPartRecord {
    pub glyph_id: u16,
    pub start_connector_length: u16,
    pub end_connector_length: u16,
    pub full_advance: u16,
    pub part_flags: u16,
}

impl MathGlyphPartRecord {
    /// Returns `true` if this part is a repeatable extender glyph (`part_flags & 0x0001 != 0`).
    #[inline]
    pub const fn is_extender(self) -> bool {
        (self.part_flags & EXTENDER_PART_FLAG) != 0
    }
}

/// OpenType `GlyphAssembly` subtable describing multi-piece extensible glyph assembly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MathGlyphAssembly {
    pub italics_correction: MathValueRecord,
    pub parts: Vec<MathGlyphPartRecord>,
}

impl MathGlyphAssembly {
    fn parse(data: &[u8], offset: usize) -> MathResult<Self> {
        let mut r = BeReader::new(data, offset, "GlyphAssembly")?;
        let italics_correction = r.read_math_value(offset, "GlyphAssembly.italicsCorrection")?;
        let part_count = usize::from(r.read_u16("GlyphAssembly.partCount")?);
        let mut parts = Vec::with_capacity(part_count);
        for _ in 0..part_count {
            parts.push(MathGlyphPartRecord {
                glyph_id: r.read_u16("GlyphPartRecord.glyphID")?,
                start_connector_length: r.read_u16("GlyphPartRecord.startConnectorLength")?,
                end_connector_length: r.read_u16("GlyphPartRecord.endConnectorLength")?,
                full_advance: r.read_u16("GlyphPartRecord.fullAdvance")?,
                part_flags: r.read_u16("GlyphPartRecord.partFlags")?,
            });
        }
        Ok(Self {
            italics_correction,
            parts,
        })
    }

    fn write_to(&self, writer: &mut BeWriter) -> MathResult<()> {
        let base = writer.len();
        writer.write_i16(self.italics_correction.value);
        let dt_slot = writer.reserve_offset16();
        writer.write_u16(self.parts.len() as u16);
        for part in &self.parts {
            writer.write_u16(part.glyph_id);
            writer.write_u16(part.start_connector_length);
            writer.write_u16(part.end_connector_length);
            writer.write_u16(part.full_advance);
            writer.write_u16(part.part_flags);
        }
        if let Some(dt) = &self.italics_correction.device_table {
            let target = writer.len();
            writer.patch_offset16(dt_slot, base, target, "GlyphAssembly.deviceTable")?;
            dt.write_to(writer);
        }
        Ok(())
    }
}

/// OpenType `MathGlyphConstruction` subtable for one base glyph (either vertical or horizontal).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenTypeGlyphConstruction {
    pub glyph_assembly: Option<MathGlyphAssembly>,
    pub variants: Vec<MathVariantRecord>,
}

impl OpenTypeGlyphConstruction {
    fn parse(data: &[u8], offset: usize) -> MathResult<Self> {
        let mut r = BeReader::new(data, offset, "MathGlyphConstruction")?;
        let asm_off = r.read_u16("MathGlyphConstruction.glyphAssemblyOffset")?;
        let variant_count = usize::from(r.read_u16("MathGlyphConstruction.variantCount")?);
        let mut variants = Vec::with_capacity(variant_count);
        for _ in 0..variant_count {
            variants.push(MathVariantRecord {
                variant_glyph: r.read_u16("MathGlyphVariantRecord.variantGlyph")?,
                advance_measurement: r.read_u16("MathGlyphVariantRecord.advanceMeasurement")?,
            });
        }
        let glyph_assembly = if asm_off != 0 {
            Some(MathGlyphAssembly::parse(
                data,
                offset + usize::from(asm_off),
            )?)
        } else {
            None
        };
        Ok(Self {
            glyph_assembly,
            variants,
        })
    }

    fn write_to(&self, writer: &mut BeWriter) -> MathResult<()> {
        let base = writer.len();
        let asm_slot = writer.reserve_offset16();
        writer.write_u16(self.variants.len() as u16);
        for v in &self.variants {
            writer.write_u16(v.variant_glyph);
            writer.write_u16(v.advance_measurement);
        }
        if let Some(asm) = &self.glyph_assembly {
            let target = writer.len();
            writer.patch_offset16(asm_slot, base, target, "MathGlyphConstruction.assembly")?;
            asm.write_to(writer)?;
        }
        Ok(())
    }
}

/// Concrete placed glyph piece produced by the `GlyphAssembly` connector-overlap solver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedAssemblyPiece {
    pub glyph_id: u16,
    /// Offset along the stretch axis (vertical bottom-to-top or horizontal left-to-right) in FUnits.
    pub axis_offset_funits: i32,
    pub full_advance_funits: u16,
    pub is_extender: bool,
}

/// Result of optical size selection for a stretchy vertical or horizontal math glyph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpticalGlyphPlan {
    /// A single pre-designed optical size variant satisfies the target span.
    SingleVariant { glyph_id: u16, advance_funits: u16 },
    /// Multi-piece assembled glyph built from `GlyphAssembly` parts & extenders.
    Assembled {
        pieces: Vec<PlacedAssemblyPiece>,
        total_advance_funits: i32,
        extender_repeats: usize,
        italics_correction_funits: i16,
    },
    /// No variant or assembly exists for the requested base glyph (caller should fall back to
    /// pure-vector synthesis in [`super::vector_constructs`]).
    FallbackToVector,
}

/// Parsed OpenType `MathVariants` subtable containing vertical & horizontal glyph constructions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenTypeMathVariants {
    pub min_connector_overlap: u16,
    pub vert_constructions: BTreeMap<u16, OpenTypeGlyphConstruction>,
    pub horiz_constructions: BTreeMap<u16, OpenTypeGlyphConstruction>,
}

impl OpenTypeMathVariants {
    /// Select the best vertical size variant or multi-piece assembly for `base_glyph`
    /// covering at least `target_height_funits`.
    pub fn resolve_vertical(&self, base_glyph: u16, target_height_funits: u32) -> OpticalGlyphPlan {
        match self.vert_constructions.get(&base_glyph) {
            Some(c) => resolve_construction(c, self.min_connector_overlap, target_height_funits),
            None => OpticalGlyphPlan::FallbackToVector,
        }
    }

    /// Select the best horizontal size variant or multi-piece assembly for `base_glyph`
    /// covering at least `target_width_funits`.
    pub fn resolve_horizontal(
        &self,
        base_glyph: u16,
        target_width_funits: u32,
    ) -> OpticalGlyphPlan {
        match self.horiz_constructions.get(&base_glyph) {
            Some(c) => resolve_construction(c, self.min_connector_overlap, target_width_funits),
            None => OpticalGlyphPlan::FallbackToVector,
        }
    }

    fn parse(data: &[u8], offset: usize) -> MathResult<Self> {
        let mut r = BeReader::new(data, offset, "MathVariants")?;
        let min_connector_overlap = r.read_u16("MathVariants.minConnectorOverlap")?;
        let vert_cov_off = r.read_u16("MathVariants.vertGlyphCoverageOffset")?;
        let horiz_cov_off = r.read_u16("MathVariants.horizGlyphCoverageOffset")?;
        let vert_count = usize::from(r.read_u16("MathVariants.vertGlyphCount")?);
        let horiz_count = usize::from(r.read_u16("MathVariants.horizGlyphCount")?);

        let mut vert_offsets = Vec::with_capacity(vert_count);
        for _ in 0..vert_count {
            vert_offsets.push(r.read_u16("MathVariants.vertGlyphConstructionOffset")?);
        }
        let mut horiz_offsets = Vec::with_capacity(horiz_count);
        for _ in 0..horiz_count {
            horiz_offsets.push(r.read_u16("MathVariants.horizGlyphConstructionOffset")?);
        }

        let vert_glyphs = if vert_cov_off != 0 {
            parse_coverage_table(data, offset + usize::from(vert_cov_off))?
        } else {
            Vec::new()
        };
        let horiz_glyphs = if horiz_cov_off != 0 {
            parse_coverage_table(data, offset + usize::from(horiz_cov_off))?
        } else {
            Vec::new()
        };

        let mut vert_constructions = BTreeMap::new();
        for (gid, rel) in vert_glyphs.into_iter().zip(vert_offsets) {
            if rel != 0 {
                let c = OpenTypeGlyphConstruction::parse(data, offset + usize::from(rel))?;
                vert_constructions.insert(gid, c);
            }
        }

        let mut horiz_constructions = BTreeMap::new();
        for (gid, rel) in horiz_glyphs.into_iter().zip(horiz_offsets) {
            if rel != 0 {
                let c = OpenTypeGlyphConstruction::parse(data, offset + usize::from(rel))?;
                horiz_constructions.insert(gid, c);
            }
        }

        Ok(Self {
            min_connector_overlap,
            vert_constructions,
            horiz_constructions,
        })
    }

    fn write_to(&self, writer: &mut BeWriter) -> MathResult<()> {
        let base = writer.len();
        writer.write_u16(self.min_connector_overlap);
        let slot_vert_cov = writer.reserve_offset16();
        let slot_horiz_cov = writer.reserve_offset16();
        writer.write_u16(self.vert_constructions.len() as u16);
        writer.write_u16(self.horiz_constructions.len() as u16);

        let mut vert_slots = Vec::with_capacity(self.vert_constructions.len());
        let mut vert_glyphs = Vec::with_capacity(self.vert_constructions.len());
        for (&gid, c) in &self.vert_constructions {
            vert_glyphs.push(gid);
            vert_slots.push((writer.reserve_offset16(), c));
        }

        let mut horiz_slots = Vec::with_capacity(self.horiz_constructions.len());
        let mut horiz_glyphs = Vec::with_capacity(self.horiz_constructions.len());
        for (&gid, c) in &self.horiz_constructions {
            horiz_glyphs.push(gid);
            horiz_slots.push((writer.reserve_offset16(), c));
        }

        if !vert_glyphs.is_empty() {
            let target = writer.len();
            writer.patch_offset16(slot_vert_cov, base, target, "MathVariants.vertCoverage")?;
            write_coverage_table(writer, &vert_glyphs, false);
        }
        if !horiz_glyphs.is_empty() {
            let target = writer.len();
            writer.patch_offset16(slot_horiz_cov, base, target, "MathVariants.horizCoverage")?;
            write_coverage_table(writer, &horiz_glyphs, false);
        }

        for (slot, c) in vert_slots {
            let target = writer.len();
            writer.patch_offset16(slot, base, target, "MathVariants.vertConstruction")?;
            c.write_to(writer)?;
        }
        for (slot, c) in horiz_slots {
            let target = writer.len();
            writer.patch_offset16(slot, base, target, "MathVariants.horizConstruction")?;
            c.write_to(writer)?;
        }
        Ok(())
    }
}

/// Solve OpenType `MathGlyphConstruction` variant ladder + `GlyphAssembly` connector overlap.
fn resolve_construction(
    construction: &OpenTypeGlyphConstruction,
    min_connector_overlap: u16,
    target_funits: u32,
) -> OpticalGlyphPlan {
    // 1. Check pre-designed size variants in order; pick the first with advance >= target.
    for v in &construction.variants {
        if u32::from(v.advance_measurement) >= target_funits {
            return OpticalGlyphPlan::SingleVariant {
                glyph_id: v.variant_glyph,
                advance_funits: v.advance_measurement,
            };
        }
    }

    // 2. If a GlyphAssembly is present, determine the minimum extender repeat count `k`
    //    such that total span >= target_funits, then distribute overlap uniformly across joints.
    if let Some(asm) = &construction.glyph_assembly
        && !asm.parts.is_empty()
    {
        return solve_glyph_assembly(asm, min_connector_overlap, target_funits);
    }

    // 3. Otherwise fall back to the largest available discrete variant if any exist.
    if let Some(largest) = construction.variants.last() {
        return OpticalGlyphPlan::SingleVariant {
            glyph_id: largest.variant_glyph,
            advance_funits: largest.advance_measurement,
        };
    }

    OpticalGlyphPlan::FallbackToVector
}

fn solve_glyph_assembly(
    asm: &MathGlyphAssembly,
    min_connector_overlap: u16,
    target_funits: u32,
) -> OpticalGlyphPlan {
    let min_ov = i32::from(min_connector_overlap);
    let has_extender = asm.parts.iter().any(|p| p.is_extender());

    let expand_parts = |repeats: usize| -> Vec<MathGlyphPartRecord> {
        let mut seq = Vec::new();
        for &part in &asm.parts {
            if part.is_extender() {
                for _ in 0..repeats {
                    seq.push(part);
                }
            } else {
                seq.push(part);
            }
        }
        seq
    };

    let measure_bounds = |seq: &[MathGlyphPartRecord]| -> (i32, i32) {
        if seq.is_empty() {
            return (0, 0);
        }
        let mut min_span = i32::from(seq[0].full_advance);
        let mut max_span = i32::from(seq[0].full_advance);
        for pair in seq.windows(2) {
            let prev = pair[0];
            let next = pair[1];
            let max_ov = i32::from(prev.end_connector_length)
                .min(i32::from(next.start_connector_length))
                .min(i32::from(prev.full_advance))
                .min(i32::from(next.full_advance));
            let lo_ov = min_ov.min(max_ov).max(0);
            let hi_ov = max_ov.max(lo_ov);
            min_span += i32::from(next.full_advance) - hi_ov;
            max_span += i32::from(next.full_advance) - lo_ov;
        }
        (min_span, max_span)
    };

    let mut chosen_repeats = 0usize;
    let mut chosen_seq = expand_parts(0);
    if has_extender {
        for r in 0..=MAX_ASSEMBLY_EXTENDER_REPEATS {
            let seq = expand_parts(r);
            let (_, max_span) = measure_bounds(&seq);
            chosen_repeats = r;
            chosen_seq = seq;
            if max_span >= target_funits as i32 && !chosen_seq.is_empty() {
                break;
            }
        }
    }

    if chosen_seq.is_empty() {
        return OpticalGlyphPlan::FallbackToVector;
    }

    // Compute exact per-joint overlaps to hit `target_funits` as closely as possible without
    // violating connector limits.
    let (min_span, max_span) = measure_bounds(&chosen_seq);
    let clamped_target = (target_funits as i32).clamp(min_span, max_span);
    let slack_range = (max_span - min_span).max(0);
    let desired_extra_overlap = (max_span - clamped_target).max(0);

    let mut pieces = Vec::with_capacity(chosen_seq.len());
    let mut cursor = 0i32;
    pieces.push(PlacedAssemblyPiece {
        glyph_id: chosen_seq[0].glyph_id,
        axis_offset_funits: 0,
        full_advance_funits: chosen_seq[0].full_advance,
        is_extender: chosen_seq[0].is_extender(),
    });
    cursor += i32::from(chosen_seq[0].full_advance);

    for pair in chosen_seq.windows(2) {
        let prev = pair[0];
        let next = pair[1];
        let max_ov = i32::from(prev.end_connector_length)
            .min(i32::from(next.start_connector_length))
            .min(i32::from(prev.full_advance))
            .min(i32::from(next.full_advance));
        let lo_ov = min_ov.min(max_ov).max(0);
        let hi_ov = max_ov.max(lo_ov);
        let joint_slack = hi_ov - lo_ov;
        let overlap = if slack_range > 0 && joint_slack > 0 {
            let extra = (i64::from(desired_extra_overlap) * i64::from(joint_slack)
                / i64::from(slack_range)) as i32;
            (lo_ov + extra).clamp(lo_ov, hi_ov)
        } else {
            lo_ov
        };
        let piece_offset = cursor - overlap;
        pieces.push(PlacedAssemblyPiece {
            glyph_id: next.glyph_id,
            axis_offset_funits: piece_offset,
            full_advance_funits: next.full_advance,
            is_extender: next.is_extender(),
        });
        cursor = piece_offset + i32::from(next.full_advance);
    }

    OpticalGlyphPlan::Assembled {
        pieces,
        total_advance_funits: cursor,
        extender_repeats: chosen_repeats,
        italics_correction_funits: asm.italics_correction.value,
    }
}

// ---------------------------------------------------------------------------
// Top-Level OpenTypeMathTable + Binary Parse / Encode + SFNT Extraction
// ---------------------------------------------------------------------------

/// Complete parsed OpenType `MATH` table (v1.0) paired with its font's `units_per_em`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTypeMathTable {
    pub major_version: u16,
    pub minor_version: u16,
    pub units_per_em: u16,
    pub constants: OpenTypeMathConstants,
    pub glyph_info: OpenTypeMathGlyphInfo,
    pub variants: OpenTypeMathVariants,
}

impl Default for OpenTypeMathTable {
    fn default() -> Self {
        Self::hancom_default()
    }
}

impl OpenTypeMathTable {
    /// Construct a default Hancom-calibrated fallback `MATH` table (1000 UPM).
    pub fn hancom_default() -> Self {
        Self {
            major_version: 1,
            minor_version: 0,
            units_per_em: 1000,
            constants: OpenTypeMathConstants::hancom_eq_defaults(1000),
            glyph_info: OpenTypeMathGlyphInfo::default(),
            variants: OpenTypeMathVariants {
                min_connector_overlap: 40,
                vert_constructions: BTreeMap::new(),
                horiz_constructions: BTreeMap::new(),
            },
        }
    }

    /// Construct a default Latin Modern fallback `MATH` table (1000 UPM).
    pub fn latin_modern_default() -> Self {
        Self {
            major_version: 1,
            minor_version: 0,
            units_per_em: 1000,
            constants: OpenTypeMathConstants::latin_modern_defaults(1000),
            glyph_info: OpenTypeMathGlyphInfo::default(),
            variants: OpenTypeMathVariants {
                min_connector_overlap: 40,
                vert_constructions: BTreeMap::new(),
                horiz_constructions: BTreeMap::new(),
            },
        }
    }

    /// Construct a default Cambria Math fallback `MATH` table (2048 UPM).
    pub fn cambria_default() -> Self {
        Self {
            major_version: 1,
            minor_version: 0,
            units_per_em: 2048,
            constants: OpenTypeMathConstants::cambria_math_defaults(2048),
            glyph_info: OpenTypeMathGlyphInfo::default(),
            variants: OpenTypeMathVariants {
                min_connector_overlap: 80,
                vert_constructions: BTreeMap::new(),
                horiz_constructions: BTreeMap::new(),
            },
        }
    }

    /// Parse a raw OpenType `MATH` table byte slice with the supplied `units_per_em`.
    pub fn parse_raw(data: &[u8], units_per_em: u16) -> MathResult<Self> {
        if units_per_em == 0 {
            return Err(MathTableError::ZeroUnitsPerEm);
        }
        let mut r = BeReader::new(data, 0, "MATH.Header")?;
        if r.remaining() < MATH_HEADER_LEN {
            return Err(MathTableError::Truncated {
                context: "MATH.Header",
                offset: 0,
                needed: MATH_HEADER_LEN,
                available: r.remaining(),
            });
        }
        let major_version = r.read_u16("MATH.majorVersion")?;
        let minor_version = r.read_u16("MATH.minorVersion")?;
        if major_version != 1 {
            return Err(MathTableError::InvalidVersion {
                major: major_version,
                minor: minor_version,
            });
        }
        let constants_off = r.read_u16("MATH.mathConstantsOffset")?;
        let glyph_info_off = r.read_u16("MATH.mathGlyphInfoOffset")?;
        let variants_off = r.read_u16("MATH.mathVariantsOffset")?;

        let constants = if constants_off != 0 {
            OpenTypeMathConstants::parse(data, usize::from(constants_off))?
        } else {
            OpenTypeMathConstants::latin_modern_defaults(units_per_em)
        };

        let glyph_info = if glyph_info_off != 0 {
            OpenTypeMathGlyphInfo::parse(data, usize::from(glyph_info_off))?
        } else {
            OpenTypeMathGlyphInfo::default()
        };

        let variants = if variants_off != 0 {
            OpenTypeMathVariants::parse(data, usize::from(variants_off))?
        } else {
            OpenTypeMathVariants::default()
        };

        Ok(Self {
            major_version,
            minor_version,
            units_per_em,
            constants,
            glyph_info,
            variants,
        })
    }

    /// Parse a `MATH` table directly from a complete TrueType/OpenType SFNT font binary
    /// (reading `head.unitsPerEm` automatically if present, defaulting to 1000 UPM).
    pub fn parse_from_sfnt(sfnt_bytes: &[u8]) -> MathResult<Self> {
        let (math_slice, upm) = extract_math_and_upm_from_sfnt(sfnt_bytes)?;
        Self::parse_raw(math_slice, upm)
    }

    /// Auto-detect whether `bytes` is an SFNT font container or a standalone raw `MATH` table
    /// and parse it accordingly.
    pub fn parse_auto(bytes: &[u8], fallback_upm: u16) -> MathResult<Self> {
        if bytes.len() >= 12 {
            let magic = &bytes[0..4];
            if magic == b"OTTO" || magic == [0x00, 0x01, 0x00, 0x00] || magic == b"true" {
                return Self::parse_from_sfnt(bytes);
            }
        }
        Self::parse_raw(bytes, fallback_upm)
    }

    /// Serialize this `OpenTypeMathTable` back into spec-compliant big-endian OpenType `MATH` bytes.
    pub fn to_bytes(&self) -> MathResult<Vec<u8>> {
        let mut w = BeWriter::new();
        w.write_u16(self.major_version);
        w.write_u16(self.minor_version);
        let slot_constants = w.reserve_offset16();
        let slot_glyph_info = w.reserve_offset16();
        let slot_variants = w.reserve_offset16();

        let const_off = w.len();
        w.patch_offset16(slot_constants, 0, const_off, "MATH.mathConstantsOffset")?;
        self.constants.write_to(&mut w)?;

        let has_glyph_info = !self.glyph_info.italics_correction.is_empty()
            || !self.glyph_info.top_accent_attachment.is_empty()
            || !self.glyph_info.extended_shapes.is_empty()
            || !self.glyph_info.kern_info.is_empty();
        if has_glyph_info {
            let gi_off = w.len();
            w.patch_offset16(slot_glyph_info, 0, gi_off, "MATH.mathGlyphInfoOffset")?;
            self.glyph_info.write_to(&mut w)?;
        }

        let has_variants = self.variants.min_connector_overlap != 0
            || !self.variants.vert_constructions.is_empty()
            || !self.variants.horiz_constructions.is_empty();
        if has_variants {
            let var_off = w.len();
            w.patch_offset16(slot_variants, 0, var_off, "MATH.mathVariantsOffset")?;
            self.variants.write_to(&mut w)?;
        }

        Ok(w.into_bytes())
    }

    /// Wrap this `MATH` table together with a minimal `head` table inside a valid SFNT binary.
    pub fn to_minimal_sfnt(&self) -> MathResult<Vec<u8>> {
        let math_bytes = self.to_bytes()?;
        Ok(build_minimal_sfnt(&math_bytes, self.units_per_em))
    }

    /// Resolve all 56 `MathConstants` into CSS pixels at `font_size_px`.
    pub fn scaled_constants(&self, font_size_px: f64) -> ScaledMathConstants {
        self.constants.scale_to_px(font_size_px, self.units_per_em)
    }

    /// Convert a raw FUnit distance to CSS pixels using this table's `units_per_em`.
    #[inline]
    pub fn funits_to_px(&self, funits: f64, font_size_px: f64) -> f64 {
        funits * (font_size_px / f64::from(self.units_per_em.max(1)))
    }

    /// Convert CSS pixels to FUnits using this table's `units_per_em`.
    #[inline]
    pub fn px_to_funits(&self, px: f64, font_size_px: f64) -> f64 {
        if font_size_px <= 1e-9 {
            0.0
        } else {
            px * (f64::from(self.units_per_em.max(1)) / font_size_px)
        }
    }
}

// ---------------------------------------------------------------------------
// SFNT Extraction & Minimal SFNT Builder
// ---------------------------------------------------------------------------

/// Extract the raw `MATH` table slice and `head.unitsPerEm` from an SFNT (`.otf`/`.ttf`) binary.
pub fn extract_math_and_upm_from_sfnt(sfnt: &[u8]) -> MathResult<(&[u8], u16)> {
    let mut r = BeReader::new(sfnt, 0, "SFNT.Header")?;
    let sfnt_ver = r.read_bytes::<4>("SFNT.sfntVersion")?;
    if sfnt_ver != *b"OTTO" && sfnt_ver != [0x00, 0x01, 0x00, 0x00] && sfnt_ver != *b"true" {
        return Err(MathTableError::MalformedSfnt("unrecognized sfntVersion"));
    }
    let num_tables = usize::from(r.read_u16("SFNT.numTables")?);
    let _search_range = r.read_u16("SFNT.searchRange")?;
    let _entry_selector = r.read_u16("SFNT.entrySelector")?;
    let _range_shift = r.read_u16("SFNT.rangeShift")?;

    let mut math_span: Option<(usize, usize)> = None;
    let mut head_span: Option<(usize, usize)> = None;

    for _ in 0..num_tables {
        let tag = r.read_bytes::<4>("SFNT.TableRecord.tag")?;
        let _checksum = r.read_u32("SFNT.TableRecord.checkSum")?;
        let offset = r.read_u32("SFNT.TableRecord.offset")? as usize;
        let length = r.read_u32("SFNT.TableRecord.length")? as usize;

        if tag == OT_TAG_MATH {
            math_span = Some((offset, length));
        } else if tag == OT_TAG_HEAD {
            head_span = Some((offset, length));
        }
    }

    let (math_off, math_len) = math_span.ok_or(MathTableError::TableNotFound)?;
    let math_end = math_off
        .checked_add(math_len)
        .ok_or(MathTableError::InvalidOffset {
            context: "SFNT.MATH",
            offset: math_off,
            table_len: sfnt.len(),
        })?;
    if math_end > sfnt.len() {
        return Err(MathTableError::Truncated {
            context: "SFNT.MATH",
            offset: math_off,
            needed: math_len,
            available: sfnt.len().saturating_sub(math_off),
        });
    }

    let upm = if let Some((head_off, head_len)) = head_span
        && head_len >= 20
        && head_off.saturating_add(20) <= sfnt.len()
    {
        let raw_upm = u16::from_be_bytes([sfnt[head_off + 18], sfnt[head_off + 19]]);
        if raw_upm > 0 { raw_upm } else { 1000 }
    } else {
        1000
    };

    Ok((&sfnt[math_off..math_end], upm))
}

fn sfnt_checksum(bytes: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b0 = u32::from(bytes[i]);
        let b1 = u32::from(bytes.get(i + 1).copied().unwrap_or(0));
        let b2 = u32::from(bytes.get(i + 2).copied().unwrap_or(0));
        let b3 = u32::from(bytes.get(i + 3).copied().unwrap_or(0));
        let word = (b0 << 24) | (b1 << 16) | (b2 << 8) | b3;
        sum = sum.wrapping_add(word);
        i += 4;
    }
    sum
}

/// Build a minimal valid OpenType SFNT container holding `MATH` and `head` tables
/// (with `head.unitsPerEm = units_per_em` and valid table checksums).
pub fn build_minimal_sfnt(math_bytes: &[u8], units_per_em: u16) -> Vec<u8> {
    let upm = units_per_em.max(1);
    let mut head = [0u8; 54];
    // head majorVersion = 1, minorVersion = 0
    head[0..2].copy_from_slice(&1u16.to_be_bytes());
    // magicNumber = 0x5F0F3CF5 at offset 12
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    // unitsPerEm at offset 18
    head[18..20].copy_from_slice(&upm.to_be_bytes());

    let mut tables: [([u8; 4], &[u8]); 2] = [(OT_TAG_MATH, math_bytes), (OT_TAG_HEAD, &head)];
    tables.sort_by_key(|(tag, _)| *tag);

    let mut w = BeWriter::new();
    // SFNT offset table (12 bytes) + 2 table records (32 bytes) = 44 bytes
    w.write_bytes(b"OTTO");
    w.write_u16(2); // numTables
    w.write_u16(32); // searchRange
    w.write_u16(1); // entrySelector
    w.write_u16(0); // rangeShift

    let mut data_offset = 12 + 2 * 16;
    let mut padded_offsets = [0usize; 2];
    for (idx, (tag, data)) in tables.iter().enumerate() {
        w.write_bytes(tag);
        w.write_u32(sfnt_checksum(data));
        w.write_u32(data_offset as u32);
        w.write_u32(data.len() as u32);
        padded_offsets[idx] = data_offset;
        let padded_len = (data.len() + 3) & !3;
        data_offset += padded_len;
    }

    for (_, data) in tables {
        w.write_bytes(data);
        w.pad_to_4();
    }

    let _ = padded_offsets;
    w.into_bytes()
}

// ---------------------------------------------------------------------------
// Ergonomic Synthetic Table Builder
// ---------------------------------------------------------------------------

/// Fluent builder for constructing synthetic [`OpenTypeMathTable`] instances for tests,
/// fontless fallback rendering, and custom font overrides.
#[derive(Debug, Clone)]
pub struct MathTableBuilder {
    table: OpenTypeMathTable,
}

impl Default for MathTableBuilder {
    fn default() -> Self {
        Self::new(1000)
    }
}

impl MathTableBuilder {
    /// Start from Latin Modern defaults at `units_per_em`.
    pub fn new(units_per_em: u16) -> Self {
        let upm = units_per_em.max(1);
        Self {
            table: OpenTypeMathTable {
                major_version: 1,
                minor_version: 0,
                units_per_em: upm,
                constants: OpenTypeMathConstants::latin_modern_defaults(upm),
                glyph_info: OpenTypeMathGlyphInfo::default(),
                variants: OpenTypeMathVariants {
                    min_connector_overlap: (f64::from(upm) * 0.04).round() as u16,
                    vert_constructions: BTreeMap::new(),
                    horiz_constructions: BTreeMap::new(),
                },
            },
        }
    }

    /// Start from Cambria Math defaults (2048 UPM).
    pub fn cambria() -> Self {
        Self {
            table: OpenTypeMathTable::cambria_default(),
        }
    }

    /// Start from Hancom EqEdit defaults (1000 UPM).
    pub fn hancom() -> Self {
        Self {
            table: OpenTypeMathTable::hancom_default(),
        }
    }

    /// Replace all 56 constants.
    pub fn with_constants(mut self, constants: OpenTypeMathConstants) -> Self {
        self.table.constants = constants;
        self
    }

    /// Mutate the 56 constants in place via closure.
    pub fn edit_constants(mut self, f: impl FnOnce(&mut OpenTypeMathConstants)) -> Self {
        f(&mut self.table.constants);
        self
    }

    /// Add an italic correction record for `glyph_id`.
    pub fn add_italic_correction(mut self, glyph_id: u16, value: i16) -> Self {
        self.table
            .glyph_info
            .italics_correction
            .insert(glyph_id, MathValueRecord::new(value));
        self
    }

    /// Add an italic correction with a [`MathDeviceTable`].
    pub fn add_italic_correction_record(mut self, glyph_id: u16, rec: MathValueRecord) -> Self {
        self.table
            .glyph_info
            .italics_correction
            .insert(glyph_id, rec);
        self
    }

    /// Add a top-accent horizontal attachment point for `glyph_id`.
    pub fn add_top_accent_attachment(mut self, glyph_id: u16, value: i16) -> Self {
        self.table
            .glyph_info
            .top_accent_attachment
            .insert(glyph_id, MathValueRecord::new(value));
        self
    }

    /// Flag `glyph_id` as an extended shape in `ExtendedShapeCoverage`.
    pub fn add_extended_shape(mut self, glyph_id: u16) -> Self {
        self.table.glyph_info.extended_shapes.insert(glyph_id);
        self
    }

    /// Attach a 4-corner staircase kerning record for `glyph_id`.
    pub fn add_kern_corners(mut self, glyph_id: u16, corners: MathKernCorners) -> Self {
        self.table.glyph_info.kern_info.insert(glyph_id, corners);
        self
    }

    /// Set `MathVariants.minConnectorOverlap`.
    pub fn with_min_connector_overlap(mut self, overlap: u16) -> Self {
        self.table.variants.min_connector_overlap = overlap;
        self
    }

    /// Register a vertical glyph construction for `base_glyph`.
    pub fn add_vertical_construction(
        mut self,
        base_glyph: u16,
        construction: OpenTypeGlyphConstruction,
    ) -> Self {
        self.table
            .variants
            .vert_constructions
            .insert(base_glyph, construction);
        self
    }

    /// Register a horizontal glyph construction for `base_glyph`.
    pub fn add_horizontal_construction(
        mut self,
        base_glyph: u16,
        construction: OpenTypeGlyphConstruction,
    ) -> Self {
        self.table
            .variants
            .horiz_constructions
            .insert(base_glyph, construction);
        self
    }

    /// Finalize and return the constructed [`OpenTypeMathTable`].
    pub fn build(self) -> OpenTypeMathTable {
        self.table
    }

    /// Finalize and serialize directly to raw OpenType `MATH` binary bytes.
    pub fn build_bytes(self) -> MathResult<Vec<u8>> {
        self.table.to_bytes()
    }
}
