//! Pure-Rust OpenType Variable Fonts parser & interpolator:
//! - `fvar`: Variation axes (`wght`/`wdth`/`opsz`/`ital`/`slnt`) & named instances
//! - `avar`: Piecewise-linear normalized coordinate segment mapping
//! - `ItemVariationStore` + `DeltaSetIndexMap`: Region scalar evaluation & delta set decoding
//! - `HVAR`: Variable glyph advance widths, left side bearings, and right side bearings
//! - `MVAR`: Variable ascender, descender, line gap, underline, strikeout, x-height, and cap-height metrics

use super::{
    extract_sfnt_tables, read_f2dot14, read_fixed_16_16, read_i8, read_i16, read_i32, read_tag,
    read_u8, read_u16, read_u32,
};

// Standard OpenType registered variation axis tags.
pub const AXIS_WGHT: [u8; 4] = *b"wght";
pub const AXIS_WDTH: [u8; 4] = *b"wdth";
pub const AXIS_OPSZ: [u8; 4] = *b"opsz";
pub const AXIS_ITAL: [u8; 4] = *b"ital";
pub const AXIS_SLNT: [u8; 4] = *b"slnt";

/// `fvar` axis flag: axis should not be exposed directly in user interfaces.
pub const FVAR_AXIS_FLAG_HIDDEN: u16 = 0x0001;

// Standard OpenType `MVAR` metric value tags.
pub const MVAR_HASC: [u8; 4] = *b"hasc";
pub const MVAR_HDSC: [u8; 4] = *b"hdsc";
pub const MVAR_HLGP: [u8; 4] = *b"hlgp";
pub const MVAR_UNDO: [u8; 4] = *b"undo";
pub const MVAR_UNDS: [u8; 4] = *b"unds";
pub const MVAR_STRO: [u8; 4] = *b"stro";
pub const MVAR_STRS: [u8; 4] = *b"strs";
pub const MVAR_XHGT: [u8; 4] = *b"xhgt";
pub const MVAR_CPHT: [u8; 4] = *b"cpht";
pub const MVAR_VASC: [u8; 4] = *b"vasc";
pub const MVAR_VDSC: [u8; 4] = *b"vdsc";
pub const MVAR_VLGP: [u8; 4] = *b"vlgp";

/// Maximum variation axes permitted to prevent pathological allocations on malformed tables.
const MAX_AXES: usize = 64;
/// Maximum named instances permitted when parsing `fvar`.
const MAX_INSTANCES: usize = 4096;

// ============================================================================
// 1. `fvar` — Font Variations Table
// ============================================================================

/// Single variation axis record from `fvar`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FvarAxis {
    pub tag: [u8; 4],
    pub min_value: f64,
    pub default_value: f64,
    pub max_value: f64,
    pub flags: u16,
    pub name_id: u16,
}

impl FvarAxis {
    /// Returns true if the axis carries the OpenType `HIDDEN_AXIS` flag (`0x0001`).
    #[inline]
    pub const fn is_hidden(&self) -> bool {
        (self.flags & FVAR_AXIS_FLAG_HIDDEN) != 0
    }

    /// Normalize a user-space axis value into the default normalized range `[-1.0, 1.0]`
    /// per the OpenType `fvar` specification (prior to optional `avar` mapping).
    pub fn normalize(&self, user_value: f64) -> f32 {
        if !user_value.is_finite() {
            return 0.0;
        }
        let v = user_value.clamp(self.min_value, self.max_value);
        if v < self.default_value {
            let span = self.default_value - self.min_value;
            if span > 0.0 {
                ((v - self.default_value) / span).clamp(-1.0, 0.0) as f32
            } else {
                0.0
            }
        } else if v > self.default_value {
            let span = self.max_value - self.default_value;
            if span > 0.0 {
                ((v - self.default_value) / span).clamp(0.0, 1.0) as f32
            } else {
                0.0
            }
        } else {
            0.0
        }
    }
}

/// Named variation instance record from `fvar`.
#[derive(Debug, Clone, PartialEq)]
pub struct FvarInstance {
    pub subfamily_name_id: u16,
    pub flags: u16,
    pub coordinates: Vec<f64>,
    pub postscript_name_id: Option<u16>,
}

/// Parsed OpenType `fvar` table.
#[derive(Debug, Clone, PartialEq)]
pub struct FvarTable {
    pub axes: Vec<FvarAxis>,
    pub instances: Vec<FvarInstance>,
}

impl FvarTable {
    /// Parse an OpenType `fvar` table (version 1.0).
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 16 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let minor = read_u16(data, 2)?;
        if major != 1 || minor != 0 {
            return None;
        }
        let axes_offset = usize::from(read_u16(data, 4)?);
        let axis_count = usize::from(read_u16(data, 8)?);
        let axis_size = usize::from(read_u16(data, 10)?);
        let instance_count = usize::from(read_u16(data, 12)?);
        let instance_size = usize::from(read_u16(data, 14)?);

        if axis_count > MAX_AXES || axis_size < 20 || instance_count > MAX_INSTANCES {
            return None;
        }
        let axes_bytes = axis_count.checked_mul(axis_size)?;
        let instances_offset = axes_offset.checked_add(axes_bytes)?;
        if instances_offset > data.len() {
            return None;
        }

        let mut axes = Vec::with_capacity(axis_count);
        for i in 0..axis_count {
            let off = axes_offset + i * axis_size;
            let tag = read_tag(data, off)?;
            let min_value = read_fixed_16_16(data, off + 4)?;
            let default_value = read_fixed_16_16(data, off + 8)?;
            let max_value = read_fixed_16_16(data, off + 12)?;
            let flags = read_u16(data, off + 16)?;
            let name_id = read_u16(data, off + 18)?;
            axes.push(FvarAxis {
                tag,
                min_value,
                default_value,
                max_value,
                flags,
                name_id,
            });
        }

        let min_inst_size = 4usize.checked_add(axis_count.checked_mul(4)?)?;
        let has_ps_name = instance_size >= min_inst_size + 2;
        let mut instances = Vec::new();
        if instance_count > 0 && instance_size >= min_inst_size {
            let inst_total = instance_count.checked_mul(instance_size)?;
            if instances_offset.checked_add(inst_total)? <= data.len() {
                instances.reserve(instance_count);
                for i in 0..instance_count {
                    let off = instances_offset + i * instance_size;
                    let subfamily_name_id = read_u16(data, off)?;
                    let flags = read_u16(data, off + 2)?;
                    let mut coordinates = Vec::with_capacity(axis_count);
                    for a in 0..axis_count {
                        coordinates.push(read_fixed_16_16(data, off + 4 + a * 4)?);
                    }
                    let postscript_name_id = if has_ps_name {
                        read_u16(data, off + min_inst_size)
                    } else {
                        None
                    };
                    instances.push(FvarInstance {
                        subfamily_name_id,
                        flags,
                        coordinates,
                        postscript_name_id,
                    });
                }
            }
        }

        Some(Self { axes, instances })
    }

    /// Look up a variation axis by its 4-byte OpenType tag (e.g. `AXIS_WGHT`).
    pub fn axis(&self, tag: [u8; 4]) -> Option<(usize, &FvarAxis)> {
        self.axes.iter().enumerate().find(|(_, a)| a.tag == tag)
    }

    /// Normalize `(tag, user_value)` settings into default normalized coordinates (one per axis).
    pub fn normalize_settings(&self, settings: &[([u8; 4], f64)]) -> Vec<f32> {
        let mut coords = vec![0.0f32; self.axes.len()];
        for &(tag, val) in settings {
            for (idx, axis) in self.axes.iter().enumerate() {
                if axis.tag == tag {
                    coords[idx] = axis.normalize(val);
                }
            }
        }
        coords
    }

    /// Normalize the user-space coordinates of a named instance by index.
    pub fn normalize_instance(&self, instance_index: usize) -> Option<Vec<f32>> {
        let inst = self.instances.get(instance_index)?;
        let mut coords = Vec::with_capacity(self.axes.len());
        for (axis, &val) in self.axes.iter().zip(inst.coordinates.iter()) {
            coords.push(axis.normalize(val));
        }
        Some(coords)
    }
}

// ============================================================================
// 2. `avar` — Axis Variations Table (Piecewise-Linear Segment Mapping)
// ============================================================================

/// Single `(from_coordinate, to_coordinate)` knot in an `avar` segment map (`F2DOT14`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvarAxisMap {
    pub from_coord: f32,
    pub to_coord: f32,
}

/// Piecewise-linear segment map for a single variation axis in `avar`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AvarSegmentMap {
    pub maps: Vec<AvarAxisMap>,
}

impl AvarSegmentMap {
    /// Map a default normalized coordinate `coord` (`[-1.0, 1.0]`) through this piecewise-linear map.
    pub fn map(&self, coord: f32) -> f32 {
        if self.maps.is_empty() || !coord.is_finite() {
            return coord;
        }
        let first = self.maps[0];
        if coord <= first.from_coord {
            return first.to_coord;
        }
        let last = *self.maps.last().unwrap_or(&first);
        if coord >= last.from_coord {
            return last.to_coord;
        }
        for pair in self.maps.windows(2) {
            let a = pair[0];
            let b = pair[1];
            if coord <= b.from_coord {
                let denom = b.from_coord - a.from_coord;
                if denom.abs() <= f32::EPSILON {
                    return b.to_coord;
                }
                let t = (coord - a.from_coord) / denom;
                return (a.to_coord + t * (b.to_coord - a.to_coord)).clamp(-1.0, 1.0);
            }
        }
        last.to_coord
    }
}

/// Parsed OpenType `avar` table (version 1.0+).
#[derive(Debug, Clone, PartialEq)]
pub struct AvarTable {
    pub segments: Vec<AvarSegmentMap>,
}

impl AvarTable {
    /// Parse an OpenType `avar` table.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 8 {
            return None;
        }
        let major = read_u16(data, 0)?;
        if major != 1 {
            return None;
        }
        let axis_count = usize::from(read_u16(data, 6)?);
        if axis_count > MAX_AXES {
            return None;
        }
        let mut cursor = 8usize;
        let mut segments = Vec::with_capacity(axis_count);
        for _ in 0..axis_count {
            let map_count = usize::from(read_u16(data, cursor)?);
            cursor = cursor.checked_add(2)?;
            let needed = map_count.checked_mul(4)?;
            if cursor.checked_add(needed)? > data.len() {
                return None;
            }
            let mut maps = Vec::with_capacity(map_count);
            for _ in 0..map_count {
                let from_coord = read_f2dot14(data, cursor)?;
                let to_coord = read_f2dot14(data, cursor + 2)?;
                cursor += 4;
                maps.push(AvarAxisMap {
                    from_coord,
                    to_coord,
                });
            }
            segments.push(AvarSegmentMap { maps });
        }
        Some(Self { segments })
    }

    /// Apply all per-axis piecewise-linear segment mappings in place.
    pub fn apply(&self, normalized_coords: &mut [f32]) {
        for (coord, seg) in normalized_coords.iter_mut().zip(self.segments.iter()) {
            *coord = seg.map(*coord);
        }
    }
}

// ============================================================================
// 3. `ItemVariationStore` & `DeltaSetIndexMap`
// ============================================================================

/// OpenType `RegionAxisCoordinates` tent function `(start, peak, end)` in `F2DOT14`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionAxisCoordinates {
    pub start: f32,
    pub peak: f32,
    pub end: f32,
}

impl RegionAxisCoordinates {
    /// Evaluate the OpenType tent scalar for a single axis coordinate `v` in `[-1.0, 1.0]`.
    #[inline]
    pub fn evaluate(&self, v: f32) -> f32 {
        // Per OpenType spec: a peak of 0.0 contributes scalar 1.0 (axis unconstrained).
        if self.peak == 0.0 {
            return 1.0;
        }
        // Invalid region tent (start > peak, peak > end, or crossing zero with non-zero peak).
        if self.start > self.peak || self.peak > self.end {
            return 1.0;
        }
        if self.start < 0.0 && self.end > 0.0 {
            return 1.0;
        }
        if v == self.peak {
            return 1.0;
        }
        if v < self.start || v > self.end {
            return 0.0;
        }
        if v < self.peak {
            let span = self.peak - self.start;
            if span.abs() <= f32::EPSILON {
                0.0
            } else {
                (v - self.start) / span
            }
        } else {
            let span = self.end - self.peak;
            if span.abs() <= f32::EPSILON {
                0.0
            } else {
                (self.end - v) / span
            }
        }
    }
}

/// Zero-copy OpenType `ItemVariationStore` (format 1) used by `HVAR`, `MVAR`, `VVAR`, and `GDEF`.
#[derive(Debug, Clone, Copy)]
pub struct ItemVariationStore<'a> {
    data: &'a [u8],
    region_list_off: usize,
    axis_count: u16,
    region_count: u16,
    data_count: u16,
}

impl<'a> ItemVariationStore<'a> {
    /// Parse an `ItemVariationStore` subtable starting at the beginning of `data`.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 8 {
            return None;
        }
        let format = read_u16(data, 0)?;
        if format != 1 {
            return None;
        }
        let region_list_off = read_u32(data, 2)? as usize;
        let data_count = read_u16(data, 6)?;
        let offsets_end = 8usize.checked_add(usize::from(data_count).checked_mul(4)?)?;
        if offsets_end > data.len() {
            return None;
        }

        let region_list = data.get(region_list_off..)?;
        let axis_count = read_u16(region_list, 0)?;
        let region_count = read_u16(region_list, 2)?;
        let region_bytes = usize::from(region_count)
            .checked_mul(usize::from(axis_count))?
            .checked_mul(6)?;
        if 4usize.checked_add(region_bytes)? > region_list.len() {
            return None;
        }

        Some(Self {
            data,
            region_list_off,
            axis_count,
            region_count,
            data_count,
        })
    }

    #[inline]
    pub const fn axis_count(&self) -> u16 {
        self.axis_count
    }

    #[inline]
    pub const fn region_count(&self) -> u16 {
        self.region_count
    }

    /// Evaluate the product scalar of `VariationRegion[region_index]` at `normalized_coords`.
    pub fn region_scalar(&self, region_index: u16, normalized_coords: &[f32]) -> f32 {
        if region_index >= self.region_count {
            return 0.0;
        }
        let axis_cnt = usize::from(self.axis_count);
        let region_off = self.region_list_off + 4 + usize::from(region_index) * axis_cnt * 6;
        let mut scalar = 1.0f32;
        for axis_idx in 0..axis_cnt {
            let off = region_off + axis_idx * 6;
            let Some(start) = read_f2dot14(self.data, off) else {
                return 0.0;
            };
            let Some(peak) = read_f2dot14(self.data, off + 2) else {
                return 0.0;
            };
            let Some(end) = read_f2dot14(self.data, off + 4) else {
                return 0.0;
            };
            let v = normalized_coords.get(axis_idx).copied().unwrap_or(0.0);
            let axis_scalar = RegionAxisCoordinates { start, peak, end }.evaluate(v);
            scalar *= axis_scalar;
            if scalar == 0.0 {
                return 0.0;
            }
        }
        scalar
    }

    /// Evaluate the floating-point variation delta for `(outer_index, inner_index)` at `normalized_coords`.
    pub fn evaluate_delta(
        &self,
        outer_index: u16,
        inner_index: u16,
        normalized_coords: &[f32],
    ) -> f32 {
        if outer_index >= self.data_count {
            return 0.0;
        }
        let Some(sub_off) = read_u32(self.data, 8 + usize::from(outer_index) * 4) else {
            return 0.0;
        };
        if sub_off == 0 {
            return 0.0;
        }
        let Some(sub) = self.data.get(sub_off as usize..) else {
            return 0.0;
        };
        let Some(item_count) = read_u16(sub, 0) else {
            return 0.0;
        };
        if inner_index >= item_count {
            return 0.0;
        }
        let Some(word_delta_count_raw) = read_u16(sub, 2) else {
            return 0.0;
        };
        let Some(region_idx_count) = read_u16(sub, 4) else {
            return 0.0;
        };

        let long_words = (word_delta_count_raw & 0x8000) != 0;
        let wide_count = usize::from(word_delta_count_raw & 0x7FFF);
        let reg_count = usize::from(region_idx_count);
        if wide_count > reg_count {
            return 0.0;
        }

        let reg_indices_start = 6usize;
        let Some(deltas_start) = reg_indices_start.checked_add(reg_count * 2) else {
            return 0.0;
        };

        let (wide_bytes, narrow_bytes) = if long_words {
            (4usize, 2usize)
        } else {
            (2usize, 1usize)
        };
        let row_bytes = wide_count * wide_bytes + (reg_count - wide_count) * narrow_bytes;
        let Some(row_off) = deltas_start.checked_add(usize::from(inner_index) * row_bytes) else {
            return 0.0;
        };
        if row_off.checked_add(row_bytes).is_none_or(|e| e > sub.len()) {
            return 0.0;
        }

        let mut total = 0.0f32;
        let mut cursor = row_off;
        for r in 0..reg_count {
            let Some(reg_idx) = read_u16(sub, reg_indices_start + r * 2) else {
                return 0.0;
            };
            let delta_val: i32 = if r < wide_count {
                if long_words {
                    let v = read_i32(sub, cursor).unwrap_or(0);
                    cursor += 4;
                    v
                } else {
                    let v = i32::from(read_i16(sub, cursor).unwrap_or(0));
                    cursor += 2;
                    v
                }
            } else if long_words {
                let v = i32::from(read_i16(sub, cursor).unwrap_or(0));
                cursor += 2;
                v
            } else {
                let v = i32::from(read_i8(sub, cursor).unwrap_or(0));
                cursor += 1;
                v
            };

            if delta_val != 0 {
                let scalar = self.region_scalar(reg_idx, normalized_coords);
                total += scalar * (delta_val as f32);
            }
        }
        total
    }
}

/// Zero-copy OpenType `DeltaSetIndexMap` (Formats 0 and 1) mapping glyph IDs to `(outer, inner)` indices.
#[derive(Debug, Clone, Copy)]
pub struct DeltaSetIndexMap<'a> {
    entries: &'a [u8],
    map_count: u32,
    entry_size: usize,
    inner_bits: u32,
}

impl<'a> DeltaSetIndexMap<'a> {
    /// Parse a `DeltaSetIndexMap` (Format 0 or Format 1).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        let format = read_u8(data, 0)?;
        let entry_format = read_u8(data, 1)?;
        let (map_count, header_len) = match format {
            0 => (u32::from(read_u16(data, 2)?), 4usize),
            1 => (read_u32(data, 2)?, 6usize),
            _ => return None,
        };
        let inner_bits = u32::from((entry_format & 0x0F) + 1);
        let entry_size = usize::from(((entry_format & 0x30) >> 4) + 1);
        let needed = (map_count as usize).checked_mul(entry_size)?;
        let entries = data.get(header_len..header_len.checked_add(needed)?)?;
        Some(Self {
            entries,
            map_count,
            entry_size,
            inner_bits,
        })
    }

    /// Resolve a glyph index into `(delta_set_outer_index, delta_set_inner_index)`.
    pub fn map(&self, index: u32) -> (u16, u16) {
        if self.map_count == 0 {
            return (0, 0);
        }
        let clamped = index.min(self.map_count - 1) as usize;
        let off = clamped * self.entry_size;
        let mut entry = 0u32;
        for b in 0..self.entry_size {
            entry = (entry << 8) | u32::from(self.entries[off + b]);
        }
        let inner_mask = (1u32 << self.inner_bits) - 1;
        let outer = (entry >> self.inner_bits) as u16;
        let inner = (entry & inner_mask) as u16;
        (outer, inner)
    }
}

// ============================================================================
// 4. `HVAR` — Horizontal Metrics Variations Table
// ============================================================================

/// Zero-copy OpenType `HVAR` table providing variable advance widths and side bearings.
#[derive(Debug, Clone, Copy)]
pub struct HvarTable<'a> {
    store: ItemVariationStore<'a>,
    advance_width_map: Option<DeltaSetIndexMap<'a>>,
    lsb_map: Option<DeltaSetIndexMap<'a>>,
    rsb_map: Option<DeltaSetIndexMap<'a>>,
}

impl<'a> HvarTable<'a> {
    /// Parse an OpenType `HVAR` table (version 1.0).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 20 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let minor = read_u16(data, 2)?;
        if major != 1 || minor != 0 {
            return None;
        }
        let store_off = read_u32(data, 4)? as usize;
        let adv_map_off = read_u32(data, 8)? as usize;
        let lsb_map_off = read_u32(data, 12)? as usize;
        let rsb_map_off = read_u32(data, 16)? as usize;

        let store = ItemVariationStore::parse(data.get(store_off..)?)?;
        let advance_width_map = if adv_map_off != 0 {
            Some(DeltaSetIndexMap::parse(data.get(adv_map_off..)?)?)
        } else {
            None
        };
        let lsb_map = if lsb_map_off != 0 {
            DeltaSetIndexMap::parse(data.get(lsb_map_off..)?)
        } else {
            None
        };
        let rsb_map = if rsb_map_off != 0 {
            DeltaSetIndexMap::parse(data.get(rsb_map_off..)?)
        } else {
            None
        };

        Some(Self {
            store,
            advance_width_map,
            lsb_map,
            rsb_map,
        })
    }

    /// Access the underlying `ItemVariationStore`.
    #[inline]
    pub const fn store(&self) -> &ItemVariationStore<'a> {
        &self.store
    }

    /// Evaluate the advance width delta (in font design units) for `gid` at `normalized_coords`.
    pub fn advance_width_delta(&self, gid: u16, normalized_coords: &[f32]) -> f32 {
        let (outer, inner) = match self.advance_width_map {
            Some(map) => map.map(u32::from(gid)),
            None => (0, gid),
        };
        self.store.evaluate_delta(outer, inner, normalized_coords)
    }

    /// Rounded integer advance width delta for `gid`.
    #[inline]
    pub fn advance_width_delta_i32(&self, gid: u16, normalized_coords: &[f32]) -> i32 {
        self.advance_width_delta(gid, normalized_coords).round() as i32
    }

    /// Evaluate the left side bearing delta if `lsbMappingOffset` is present.
    pub fn lsb_delta(&self, gid: u16, normalized_coords: &[f32]) -> Option<f32> {
        let map = self.lsb_map?;
        let (outer, inner) = map.map(u32::from(gid));
        Some(self.store.evaluate_delta(outer, inner, normalized_coords))
    }

    /// Evaluate the right side bearing delta if `rsbMappingOffset` is present.
    pub fn rsb_delta(&self, gid: u16, normalized_coords: &[f32]) -> Option<f32> {
        let map = self.rsb_map?;
        let (outer, inner) = map.map(u32::from(gid));
        Some(self.store.evaluate_delta(outer, inner, normalized_coords))
    }
}

// ============================================================================
// 5. `MVAR` — Metrics Variations Table
// ============================================================================

/// Evaluated variable font-wide vertical/decoration metric deltas from `MVAR`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VariableMetricsDelta {
    pub ascender: f32,
    pub descender: f32,
    pub line_gap: f32,
    pub underline_offset: f32,
    pub underline_size: f32,
    pub strikeout_offset: f32,
    pub strikeout_size: f32,
    pub x_height: f32,
    pub cap_height: f32,
    pub vert_ascender: f32,
    pub vert_descender: f32,
    pub vert_line_gap: f32,
}

/// Zero-copy OpenType `MVAR` table providing variable ascender/descender/underline/strikeout metrics.
#[derive(Debug, Clone, Copy)]
pub struct MvarTable<'a> {
    records_data: &'a [u8],
    record_size: usize,
    record_count: usize,
    store: Option<ItemVariationStore<'a>>,
}

impl<'a> MvarTable<'a> {
    /// Parse an OpenType `MVAR` table (version 1.0).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 12 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let minor = read_u16(data, 2)?;
        if major != 1 || minor != 0 {
            return None;
        }
        let record_size = usize::from(read_u16(data, 6)?);
        let record_count = usize::from(read_u16(data, 8)?);
        let store_off = usize::from(read_u16(data, 10)?);

        if record_count > 0 && record_size < 8 {
            return None;
        }
        let records_len = record_count.checked_mul(record_size)?;
        let records_data = data.get(12..12usize.checked_add(records_len)?)?;
        let store = if store_off != 0 {
            Some(ItemVariationStore::parse(data.get(store_off..)?)?)
        } else {
            None
        };

        Some(Self {
            records_data,
            record_size,
            record_count,
            store,
        })
    }

    /// Look up a single metric tag delta via binary search over sorted `ValueRecord`s.
    pub fn metric_delta(&self, tag: [u8; 4], normalized_coords: &[f32]) -> Option<f32> {
        let store = self.store?;
        let mut lo = 0usize;
        let mut hi = self.record_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = mid * self.record_size;
            let rec_tag = read_tag(self.records_data, off)?;
            match rec_tag.cmp(&tag) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let outer = read_u16(self.records_data, off + 4)?;
                    let inner = read_u16(self.records_data, off + 6)?;
                    return Some(store.evaluate_delta(outer, inner, normalized_coords));
                }
            }
        }
        None
    }

    /// Evaluate all standard font-wide metric deltas (`hasc`, `hdsc`, `hlgp`, `undo`, `unds`, `stro`, `strs`, etc.).
    pub fn evaluate_all(&self, normalized_coords: &[f32]) -> VariableMetricsDelta {
        VariableMetricsDelta {
            ascender: self
                .metric_delta(MVAR_HASC, normalized_coords)
                .unwrap_or(0.0),
            descender: self
                .metric_delta(MVAR_HDSC, normalized_coords)
                .unwrap_or(0.0),
            line_gap: self
                .metric_delta(MVAR_HLGP, normalized_coords)
                .unwrap_or(0.0),
            underline_offset: self
                .metric_delta(MVAR_UNDO, normalized_coords)
                .unwrap_or(0.0),
            underline_size: self
                .metric_delta(MVAR_UNDS, normalized_coords)
                .unwrap_or(0.0),
            strikeout_offset: self
                .metric_delta(MVAR_STRO, normalized_coords)
                .unwrap_or(0.0),
            strikeout_size: self
                .metric_delta(MVAR_STRS, normalized_coords)
                .unwrap_or(0.0),
            x_height: self
                .metric_delta(MVAR_XHGT, normalized_coords)
                .unwrap_or(0.0),
            cap_height: self
                .metric_delta(MVAR_CPHT, normalized_coords)
                .unwrap_or(0.0),
            vert_ascender: self
                .metric_delta(MVAR_VASC, normalized_coords)
                .unwrap_or(0.0),
            vert_descender: self
                .metric_delta(MVAR_VDSC, normalized_coords)
                .unwrap_or(0.0),
            vert_line_gap: self
                .metric_delta(MVAR_VLGP, normalized_coords)
                .unwrap_or(0.0),
        }
    }
}

// ============================================================================
// 6. Unified `VariableFontFace`
// ============================================================================

/// Combined variable font accessor pairing `fvar`, optional `avar`, optional `HVAR`, and optional `MVAR`.
#[derive(Debug, Clone)]
pub struct VariableFontFace<'a> {
    pub fvar: FvarTable,
    pub avar: Option<AvarTable>,
    pub hvar: Option<HvarTable<'a>>,
    pub mvar: Option<MvarTable<'a>>,
}

impl<'a> VariableFontFace<'a> {
    /// Parse `fvar`/`avar`/`HVAR`/`MVAR` directly from a raw `.ttf`/`.otf`/`.ttc` font buffer.
    pub fn parse_sfnt(font_bytes: &'a [u8], face_index: u32) -> Option<Self> {
        let tables = extract_sfnt_tables(font_bytes, face_index)?;
        let fvar = FvarTable::parse(tables.get(b"fvar").copied()?)?;
        let avar = tables.get(b"avar").copied().and_then(AvarTable::parse);
        let hvar = tables.get(b"HVAR").copied().and_then(HvarTable::parse);
        let mvar = tables.get(b"MVAR").copied().and_then(MvarTable::parse);
        Some(Self {
            fvar,
            avar,
            hvar,
            mvar,
        })
    }

    /// Normalize user-space axis settings (`wght`, `wdth`, `opsz`, `ital`, `slnt`, etc.)
    /// via `fvar` and optional `avar` piecewise-linear mapping.
    pub fn normalize_user_coords(&self, settings: &[([u8; 4], f64)]) -> Vec<f32> {
        let mut coords = self.fvar.normalize_settings(settings);
        if let Some(avar) = &self.avar {
            avar.apply(&mut coords);
        }
        coords
    }

    /// Compute the effective variable horizontal advance width (`base_advance + HVAR delta`),
    /// clamped to non-negative design units.
    pub fn variable_advance_width(
        &self,
        base_advance: u16,
        gid: u16,
        normalized_coords: &[f32],
    ) -> i32 {
        let delta = self
            .hvar
            .map(|h| h.advance_width_delta_i32(gid, normalized_coords))
            .unwrap_or(0);
        (i32::from(base_advance) + delta).max(0)
    }

    /// Evaluate font-wide variable metric deltas via `MVAR` (zeros if `MVAR` is absent).
    pub fn variable_metrics(&self, normalized_coords: &[f32]) -> VariableMetricsDelta {
        self.mvar
            .map(|m| m.evaluate_all(normalized_coords))
            .unwrap_or_default()
    }
}
