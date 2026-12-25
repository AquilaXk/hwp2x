//! Structural content-hashed (`u64` FNV-1a) `<defs>` deduplicator for SVG 2.0 Pro.
//!
//! Deduplicates all seven reusable SVG `<defs>` asset classes across single-page and
//! multi-page exports:
//! 1. `<linearGradient>` (`lgN`)
//! 2. `<radialGradient>` (`rgN`)
//! 3. `<pattern>` (`ptN`) — Hancom hatches, image tiles, and custom vector patterns
//! 4. `<clipPath>` (`cpN`) — axis-aligned rects, rounded rects, and arbitrary vector paths
//! 5. `<mask>` (`mkN`) — luminance and alpha masks composed of vector/gradient shapes
//! 6. `<filter>` (`flN`) — drop-shadow, Gaussian blur, 4x5 color matrix, Hancom image effects
//! 7. Embedded base64 `<image>` assets (`imN`) — single base64 payload shared via `<use>`
//!
//! Lookup buckets are keyed by canonical 64-bit FNV-1a hashes stored in deterministic
//! `BTreeMap` indices, with exact structural equality verification inside every bucket so
//! hash collisions can never alias distinct definitions.

use super::path_encoder::{
    CompactPathEncoder, MAX_PRECISION, PathEncoderOptions, SvgChunkSink, SvgChunkWriter,
    SvgStreamError, quantize_scaled, write_compact_hex_rgb, write_compact_number,
    write_compact_transform, write_xml_attr,
};
use crate::paint::{
    ClipShape, FillRule, GradientStop, HatchStyle, ImageEffectKind, ImageEffectSpec, ImageFillMode,
    ImageResourceId, PaintBrush, PaintColor, ResourceArena, SpreadMode, Transform2D,
};
use crate::units::RectPx;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// FNV-1a 64-bit offset basis (`0xcbf29ce484222325`).
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime (`0x0100000001b3`).
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

/// Streaming canonical 64-bit FNV-1a hasher with float quantization and `-0.0` canonicalization.
#[derive(Debug, Clone, Copy)]
pub struct Fnv1aHasher {
    state: u64,
}

impl Default for Fnv1aHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv1aHasher {
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: FNV1A_OFFSET_BASIS,
        }
    }

    #[inline]
    pub fn write_u8(&mut self, b: u8) {
        self.state ^= u64::from(b);
        self.state = self.state.wrapping_mul(FNV1A_PRIME);
    }

    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u8(b);
        }
    }

    #[inline]
    pub fn write_str(&mut self, s: &str) {
        self.write_u64(s.len() as u64);
        self.write_bytes(s.as_bytes());
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.write_u8(u8::from(v));
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_i64(&mut self, v: i64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    /// Hash a floating-point value after quantizing to `precision` decimal digits, ensuring
    /// `-0.0`, `+0.0`, `NaN`, and `±Inf` all map to identical canonical zero bits.
    #[inline]
    pub fn write_f64(&mut self, val: f64, precision: u8) {
        if let Some(scaled) = quantize_scaled(val, precision) {
            self.write_i64(scaled);
        } else if val.is_finite() {
            let clean = val + 0.0;
            self.write_u64(clean.to_bits());
        } else {
            self.write_i64(0);
        }
    }

    #[inline]
    pub fn write_color(&mut self, c: PaintColor) {
        self.write_bytes(&[c.r, c.g, c.b, c.a]);
    }

    #[inline]
    pub const fn finish(self) -> u64 {
        self.state
    }
}

/// Resource family tag for `<defs>` entries and statistics tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DefKind {
    LinearGradient,
    RadialGradient,
    Pattern,
    ClipPath,
    Mask,
    Filter,
    ImageAsset,
}

impl DefKind {
    /// Short deterministic ID prefix emitted for this definition family.
    pub const fn id_prefix(self) -> &'static str {
        match self {
            Self::LinearGradient => "lg",
            Self::RadialGradient => "rg",
            Self::Pattern => "pt",
            Self::ClipPath => "cp",
            Self::Mask => "mk",
            Self::Filter => "fl",
            Self::ImageAsset => "im",
        }
    }
}

/// Handle returned when an item is interned into [`DefsDeduplicator`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DefRef {
    pub id: String,
    pub kind: DefKind,
    pub content_hash: u64,
    pub was_dedup_hit: bool,
}

impl DefRef {
    /// Format as SVG `url(#id)` attribute value.
    pub fn as_url(&self) -> String {
        let mut s = String::with_capacity(self.id.len() + 6);
        s.push_str("url(#");
        s.push_str(&self.id);
        s.push(')');
        s
    }

    /// Format as SVG `#id` fragment reference (for `<use href="#id"/>`).
    pub fn as_href(&self) -> String {
        let mut s = String::with_capacity(self.id.len() + 1);
        s.push('#');
        s.push_str(&self.id);
        s
    }
}

/// Resolved fill/paint reference returned by [`DefsDeduplicator::intern_brush`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrushRef {
    /// Solid sRGB color (with alpha channel).
    Solid(PaintColor),
    /// Reference to a deduplicated `<defs>` gradient or pattern (`url(#id)`).
    DefUrl { def_id: String, kind: DefKind },
    /// Fully transparent / empty brush (`fill="none"`).
    None,
}

/// Canonical quantized gradient stop for collision-safe equality comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CanonicalStop {
    /// Offset quantized to 4 decimals (`0..=10000` representing `0.00%..=100.00%`).
    pub offset_bp: i32,
    pub color: PaintColor,
}

impl CanonicalStop {
    pub fn from_stop(stop: GradientStop) -> Self {
        let clamped = if stop.offset.is_finite() {
            stop.offset.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            offset_bp: (clamped * 10_000.0).round() as i32,
            color: stop.color,
        }
    }
}

/// Canonical quantized affine transform (`None` for identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CanonicalTransform {
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    e: i64,
    f: i64,
}

impl CanonicalTransform {
    fn from_transform(m: Option<Transform2D>, precision: u8) -> Option<Self> {
        let m = m?;
        if !m.is_finite() || m.is_identity() {
            return None;
        }
        let pm = precision.clamp(4, MAX_PRECISION);
        let pp = precision.min(MAX_PRECISION);
        Some(Self {
            a: quantize_scaled(m.a, pm).unwrap_or(10_000),
            b: quantize_scaled(m.b, pm).unwrap_or(0),
            c: quantize_scaled(m.c, pm).unwrap_or(0),
            d: quantize_scaled(m.d, pm).unwrap_or(10_000),
            e: quantize_scaled(m.e, pp).unwrap_or(0),
            f: quantize_scaled(m.f, pp).unwrap_or(0),
        })
    }

    fn hash_into(&self, h: &mut Fnv1aHasher) {
        h.write_i64(self.a);
        h.write_i64(self.b);
        h.write_i64(self.c);
        h.write_i64(self.d);
        h.write_i64(self.e);
        h.write_i64(self.f);
    }
}

/// Input specification for a `<linearGradient>` definition.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearGradientDef {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub user_space: bool,
    pub stops: Vec<GradientStop>,
    pub spread: SpreadMode,
    pub transform: Option<Transform2D>,
}

/// Input specification for a `<radialGradient>` definition.
#[derive(Debug, Clone, PartialEq)]
pub struct RadialGradientDef {
    pub cx: f64,
    pub cy: f64,
    pub r: f64,
    pub fx: f64,
    pub fy: f64,
    pub user_space: bool,
    pub stops: Vec<GradientStop>,
    pub spread: SpreadMode,
    pub transform: Option<Transform2D>,
}

/// Input specification for a `<pattern>` definition.
#[derive(Debug, Clone, PartialEq)]
pub enum PatternDef {
    /// Hancom 6-style hatch pattern tile.
    Hatch {
        style: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_pt: f64,
        line_width_pt: f64,
    },
    /// Tiled/aligned image fill pattern referencing an interned `<image>` def ID.
    ImageTile {
        image_def_id: String,
        tile_width: f64,
        tile_height: f64,
        mode: ImageFillMode,
        opacity: f32,
        transform: Option<Transform2D>,
    },
    /// Arbitrary vector pattern tile (pre-encoded SVG inner markup).
    CustomVector {
        width: f64,
        height: f64,
        view_box: Option<RectPx>,
        inner_svg: String,
    },
}

/// Coordinate unit space for `<mask>` definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskUnits {
    #[default]
    UserSpaceOnUse,
    ObjectBoundingBox,
}

impl MaskUnits {
    pub const fn svg_attr(self) -> &'static str {
        match self {
            Self::UserSpaceOnUse => "userSpaceOnUse",
            Self::ObjectBoundingBox => "objectBoundingBox",
        }
    }
}

/// SVG 2.0 mask compositing mode (`luminance` vs `alpha`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskType {
    #[default]
    Luminance,
    Alpha,
}

impl MaskType {
    pub const fn css_value(self) -> &'static str {
        match self {
            Self::Luminance => "luminance",
            Self::Alpha => "alpha",
        }
    }
}

/// Primitive element inside a `<mask>` definition.
#[derive(Debug, Clone, PartialEq)]
pub enum MaskPrimitive {
    Rect {
        rect: RectPx,
        fill: PaintColor,
    },
    RoundedRect {
        rect: RectPx,
        rx: f64,
        ry: f64,
        fill: PaintColor,
    },
    Ellipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        fill: PaintColor,
    },
    Path {
        d: String,
        fill: PaintColor,
        fill_rule: FillRule,
    },
    GradientRect {
        rect: RectPx,
        gradient_def_id: String,
    },
}

/// Input specification for a `<mask>` definition.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskDef {
    pub bounds: Option<RectPx>,
    pub mask_units: MaskUnits,
    pub content_units: MaskUnits,
    pub mask_type: MaskType,
    pub primitives: Vec<MaskPrimitive>,
}

/// Single SVG filter primitive for composite `<filter>` pipelines.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterPrimitive {
    DropShadow {
        dx: f64,
        dy: f64,
        std_dev: f64,
        color: PaintColor,
    },
    GaussianBlur {
        std_dev_x: f64,
        std_dev_y: f64,
    },
    ColorMatrix {
        values: [f64; 20],
    },
    Saturate {
        amount: f64,
    },
    BrightnessContrast {
        slope: f64,
        intercept: f64,
    },
    OpacityTransfer {
        alpha: f64,
    },
}

/// Input specification for a `<filter>` definition.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterDef {
    DropShadow {
        dx: f64,
        dy: f64,
        std_dev: f64,
        color: PaintColor,
    },
    GaussianBlur {
        std_dev_x: f64,
        std_dev_y: f64,
    },
    ColorMatrix {
        values: [f64; 20],
    },
    ImageEffect(ImageEffectSpec),
    Composite {
        primitives: Vec<FilterPrimitive>,
    },
}

/// Input specification for a deduplicated embedded base64 `<image>` asset.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageAssetDef {
    pub mime: String,
    pub data_base64: String,
    pub width: f64,
    pub height: f64,
    pub preserve_aspect_ratio: String,
}

/// Canonical structural key ensuring exact collision-safe deduplication across all 7 `<defs>` kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CanonicalDefKey {
    LinearGradient {
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        user_space: bool,
        spread: SpreadMode,
        transform: Option<CanonicalTransform>,
        stops: Vec<CanonicalStop>,
    },
    RadialGradient {
        cx: i64,
        cy: i64,
        r: i64,
        fx: i64,
        fy: i64,
        user_space: bool,
        spread: SpreadMode,
        transform: Option<CanonicalTransform>,
        stops: Vec<CanonicalStop>,
    },
    HatchPattern {
        style: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_q: i64,
        line_width_q: i64,
    },
    ImageTilePattern {
        image_def_id: String,
        tile_w: i64,
        tile_h: i64,
        mode: ImageFillMode,
        opacity_bp: i32,
        transform: Option<CanonicalTransform>,
    },
    CustomPattern {
        width: i64,
        height: i64,
        view_box: Option<[i64; 4]>,
        inner_svg: String,
    },
    ClipRect {
        x: i64,
        y: i64,
        w: i64,
        h: i64,
    },
    ClipRoundedRect {
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        rx: i64,
        ry: i64,
    },
    ClipPath {
        compact_d: String,
        fill_rule: FillRule,
    },
    Mask {
        bounds: Option<[i64; 4]>,
        mask_units: MaskUnits,
        content_units: MaskUnits,
        mask_type: MaskType,
        serialized_body: String,
    },
    Filter {
        serialized_body: String,
    },
    ImageAsset {
        mime: String,
        data_base64: String,
        width: i64,
        height: i64,
        preserve_aspect_ratio: String,
    },
}

/// Stored `<defs>` entry in deterministic insertion order.
#[derive(Debug, Clone)]
struct DefEntry {
    id: String,
    kind: DefKind,
    hash: u64,
    key: CanonicalDefKey,
    xml_body: String,
    use_count: usize,
}

/// Telemetry counters for `<defs>` deduplication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefsStats {
    pub linear_gradients: usize,
    pub radial_gradients: usize,
    pub patterns: usize,
    pub clip_paths: usize,
    pub masks: usize,
    pub filters: usize,
    pub image_assets: usize,
    pub total_intern_calls: usize,
    pub dedup_hits: usize,
    pub raw_bytes_estimate: usize,
    pub emitted_bytes: usize,
}

impl DefsStats {
    /// Total unique `<defs>` elements registered.
    pub const fn total_defs(&self) -> usize {
        self.linear_gradients
            + self.radial_gradients
            + self.patterns
            + self.clip_paths
            + self.masks
            + self.filters
            + self.image_assets
    }

    /// Bytes saved by reusing deduplicated `<defs>` entries instead of repeating definitions.
    pub const fn bytes_saved(&self) -> usize {
        self.raw_bytes_estimate.saturating_sub(self.emitted_bytes)
    }
}

/// Deterministic content-hashed `<defs>` deduplicator supporting gradients, patterns,
/// clip paths, masks, filters, and embedded base64 images.
#[derive(Debug, Clone)]
pub struct DefsDeduplicator {
    precision: u8,
    minify: bool,
    path_encoder: CompactPathEncoder,
    entries: Vec<DefEntry>,
    buckets: BTreeMap<u64, Vec<usize>>,
    next_seq: [usize; 7],
    stats: DefsStats,
}

impl Default for DefsDeduplicator {
    fn default() -> Self {
        Self::new(2, false)
    }
}

impl DefsDeduplicator {
    /// Create a new `<defs>` deduplicator with given decimal precision and minification mode.
    pub fn new(precision: u8, minify: bool) -> Self {
        let p = precision.min(MAX_PRECISION);
        Self {
            precision: p,
            minify,
            path_encoder: CompactPathEncoder::new(PathEncoderOptions {
                precision: p,
                omit_redundant_spaces: minify,
                ..PathEncoderOptions::default()
            }),
            entries: Vec::new(),
            buckets: BTreeMap::new(),
            next_seq: [0; 7],
            stats: DefsStats::default(),
        }
    }

    /// Returns `true` if no `<defs>` entries have been registered yet.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total unique `<defs>` definitions currently stored.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return current deduplication statistics.
    pub fn stats(&self) -> DefsStats {
        let mut s = self.stats;
        s.emitted_bytes = self.entries.iter().map(|e| e.xml_body.len()).sum();
        s
    }

    /// Return the total number of times a registered `<defs>` ID was referenced.
    pub fn use_count(&self, id: &str) -> usize {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map_or(0, |e| e.use_count)
    }

    /// Return the canonical FNV-1a content hash for a registered `<defs>` ID.
    pub fn content_hash(&self, id: &str) -> Option<u64> {
        self.entries.iter().find(|e| e.id == id).map(|e| e.hash)
    }

    /// Allocate the next deterministic ID for `kind` (`lg0`, `rg0`, `pt0`, `cp0`, `mk0`, `fl0`, `im0`).
    fn alloc_id(&mut self, kind: DefKind) -> String {
        let slot = match kind {
            DefKind::LinearGradient => 0,
            DefKind::RadialGradient => 1,
            DefKind::Pattern => 2,
            DefKind::ClipPath => 3,
            DefKind::Mask => 4,
            DefKind::Filter => 5,
            DefKind::ImageAsset => 6,
        };
        let seq = self.next_seq[slot];
        self.next_seq[slot] += 1;
        let mut id = String::with_capacity(8);
        id.push_str(kind.id_prefix());
        let _ = write!(id, "{seq}");
        id
    }

    fn increment_kind_count(&mut self, kind: DefKind) {
        match kind {
            DefKind::LinearGradient => self.stats.linear_gradients += 1,
            DefKind::RadialGradient => self.stats.radial_gradients += 1,
            DefKind::Pattern => self.stats.patterns += 1,
            DefKind::ClipPath => self.stats.clip_paths += 1,
            DefKind::Mask => self.stats.masks += 1,
            DefKind::Filter => self.stats.filters += 1,
            DefKind::ImageAsset => self.stats.image_assets += 1,
        }
    }

    /// Reset hit/usage telemetry after a pre-scan pass while keeping deterministic IDs intact.
    pub fn reset_stats_after_prescan(&mut self) {
        self.stats.total_intern_calls = 0;
        self.stats.dedup_hits = 0;
        self.stats.raw_bytes_estimate = 0;
        for entry in &mut self.entries {
            entry.use_count = 0;
        }
    }

    /// Core collision-safe interning primitive: checks exact key equality inside the FNV-1a bucket.
    fn intern_with_builder<F>(
        &mut self,
        kind: DefKind,
        hash: u64,
        key: CanonicalDefKey,
        build_xml: F,
    ) -> DefRef
    where
        F: FnOnce(&str) -> String,
    {
        self.stats.total_intern_calls += 1;
        if let Some(indices) = self.buckets.get(&hash) {
            for &idx in indices {
                if self.entries[idx].kind == kind && self.entries[idx].key == key {
                    let was_hit = self.entries[idx].use_count > 0;
                    self.entries[idx].use_count += 1;
                    if was_hit {
                        self.stats.dedup_hits += 1;
                    }
                    self.stats.raw_bytes_estimate += self.entries[idx].xml_body.len();
                    return DefRef {
                        id: self.entries[idx].id.clone(),
                        kind,
                        content_hash: hash,
                        was_dedup_hit: was_hit,
                    };
                }
            }
        }

        let id = self.alloc_id(kind);
        let xml_body = build_xml(&id);
        self.stats.raw_bytes_estimate += xml_body.len();
        self.increment_kind_count(kind);

        let entry_idx = self.entries.len();
        self.entries.push(DefEntry {
            id: id.clone(),
            kind,
            hash,
            key,
            xml_body,
            use_count: 1,
        });
        self.buckets.entry(hash).or_default().push(entry_idx);

        DefRef {
            id,
            kind,
            content_hash: hash,
            was_dedup_hit: false,
        }
    }

    /// Intern or deduplicate a `<linearGradient>`.
    pub fn intern_linear_gradient(&mut self, def: &LinearGradientDef) -> DefRef {
        let p = self.precision;
        let x0 = quantize_scaled(def.x0, p).unwrap_or(0);
        let y0 = quantize_scaled(def.y0, p).unwrap_or(0);
        let x1 = quantize_scaled(def.x1, p).unwrap_or(0);
        let y1 = quantize_scaled(def.y1, p).unwrap_or(0);
        let transform = CanonicalTransform::from_transform(def.transform, p);
        let stops: Vec<CanonicalStop> = def
            .stops
            .iter()
            .copied()
            .map(CanonicalStop::from_stop)
            .collect();

        let mut h = Fnv1aHasher::new();
        h.write_u8(1);
        h.write_i64(x0);
        h.write_i64(y0);
        h.write_i64(x1);
        h.write_i64(y1);
        h.write_bool(def.user_space);
        h.write_u8(spread_tag(def.spread));
        if let Some(t) = transform {
            h.write_bool(true);
            t.hash_into(&mut h);
        } else {
            h.write_bool(false);
        }
        h.write_u32(stops.len() as u32);
        for s in &stops {
            h.write_i32(s.offset_bp);
            h.write_color(s.color);
        }
        let hash = h.finish();

        let key = CanonicalDefKey::LinearGradient {
            x0,
            y0,
            x1,
            y1,
            user_space: def.user_space,
            spread: def.spread,
            transform,
            stops: stops.clone(),
        };

        let minify = self.minify;
        let def_clone = def.clone();
        self.intern_with_builder(DefKind::LinearGradient, hash, key, move |id| {
            let mut out = String::with_capacity(128 + stops.len() * 44);
            out.push_str("<linearGradient id=\"");
            out.push_str(id);
            out.push('"');
            if def_clone.user_space {
                out.push_str(" gradientUnits=\"userSpaceOnUse\"");
            }
            out.push_str(" x1=\"");
            write_compact_number(&mut out, def_clone.x0, p);
            if !def_clone.user_space {
                out.push('%');
            }
            out.push_str("\" y1=\"");
            write_compact_number(&mut out, def_clone.y0, p);
            if !def_clone.user_space {
                out.push('%');
            }
            out.push_str("\" x2=\"");
            write_compact_number(&mut out, def_clone.x1, p);
            if !def_clone.user_space {
                out.push('%');
            }
            out.push_str("\" y2=\"");
            write_compact_number(&mut out, def_clone.y1, p);
            if !def_clone.user_space {
                out.push('%');
            }
            out.push('"');
            write_spread_attr(&mut out, def_clone.spread);
            if let Some(m) = def_clone.transform
                && !m.is_identity()
            {
                out.push_str(" gradientTransform=\"");
                write_compact_transform(&mut out, &m, p);
                out.push('"');
            }
            out.push('>');
            write_gradient_stops(&mut out, &stops, minify);
            out.push_str("</linearGradient>");
            out
        })
    }

    /// Intern or deduplicate a `<radialGradient>`.
    pub fn intern_radial_gradient(&mut self, def: &RadialGradientDef) -> DefRef {
        let p = self.precision;
        let cx = quantize_scaled(def.cx, p).unwrap_or(0);
        let cy = quantize_scaled(def.cy, p).unwrap_or(0);
        let r = quantize_scaled(def.r.max(0.0), p).unwrap_or(0);
        let fx = quantize_scaled(def.fx, p).unwrap_or(cx);
        let fy = quantize_scaled(def.fy, p).unwrap_or(cy);
        let transform = CanonicalTransform::from_transform(def.transform, p);
        let stops: Vec<CanonicalStop> = def
            .stops
            .iter()
            .copied()
            .map(CanonicalStop::from_stop)
            .collect();

        let mut h = Fnv1aHasher::new();
        h.write_u8(2);
        h.write_i64(cx);
        h.write_i64(cy);
        h.write_i64(r);
        h.write_i64(fx);
        h.write_i64(fy);
        h.write_bool(def.user_space);
        h.write_u8(spread_tag(def.spread));
        if let Some(t) = transform {
            h.write_bool(true);
            t.hash_into(&mut h);
        } else {
            h.write_bool(false);
        }
        h.write_u32(stops.len() as u32);
        for s in &stops {
            h.write_i32(s.offset_bp);
            h.write_color(s.color);
        }
        let hash = h.finish();

        let key = CanonicalDefKey::RadialGradient {
            cx,
            cy,
            r,
            fx,
            fy,
            user_space: def.user_space,
            spread: def.spread,
            transform,
            stops: stops.clone(),
        };

        let minify = self.minify;
        let def_clone = def.clone();
        self.intern_with_builder(DefKind::RadialGradient, hash, key, move |id| {
            let mut out = String::with_capacity(144 + stops.len() * 44);
            out.push_str("<radialGradient id=\"");
            out.push_str(id);
            out.push('"');
            if def_clone.user_space {
                out.push_str(" gradientUnits=\"userSpaceOnUse\"");
            }
            out.push_str(" cx=\"");
            write_compact_number(&mut out, def_clone.cx, p);
            if !def_clone.user_space {
                out.push('%');
            }
            out.push_str("\" cy=\"");
            write_compact_number(&mut out, def_clone.cy, p);
            if !def_clone.user_space {
                out.push('%');
            }
            out.push_str("\" r=\"");
            write_compact_number(&mut out, def_clone.r.max(0.0), p);
            if !def_clone.user_space {
                out.push('%');
            }
            out.push('"');
            if fx != cx || fy != cy {
                out.push_str(" fx=\"");
                write_compact_number(&mut out, def_clone.fx, p);
                if !def_clone.user_space {
                    out.push('%');
                }
                out.push_str("\" fy=\"");
                write_compact_number(&mut out, def_clone.fy, p);
                if !def_clone.user_space {
                    out.push('%');
                }
                out.push('"');
            }
            write_spread_attr(&mut out, def_clone.spread);
            if let Some(m) = def_clone.transform
                && !m.is_identity()
            {
                out.push_str(" gradientTransform=\"");
                write_compact_transform(&mut out, &m, p);
                out.push('"');
            }
            out.push('>');
            write_gradient_stops(&mut out, &stops, minify);
            out.push_str("</radialGradient>");
            out
        })
    }

    /// Intern or deduplicate a `<pattern>` (Hancom hatch, image tile, or custom vector tile).
    pub fn intern_pattern(&mut self, def: &PatternDef) -> DefRef {
        let p = self.precision;
        let minify = self.minify;
        match def {
            PatternDef::Hatch {
                style,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                let sp = if spacing_pt.is_finite() && *spacing_pt > 0.5 {
                    *spacing_pt
                } else {
                    6.0
                };
                let lw = if line_width_pt.is_finite() && *line_width_pt > 0.05 {
                    *line_width_pt
                } else {
                    0.8
                };
                let spacing_q = quantize_scaled(sp, p).unwrap_or(600);
                let line_width_q = quantize_scaled(lw, p).unwrap_or(80);

                let mut h = Fnv1aHasher::new();
                h.write_u8(3);
                h.write_u8(hatch_tag(*style));
                h.write_color(*fg);
                if let Some(bg_c) = bg {
                    h.write_bool(true);
                    h.write_color(*bg_c);
                } else {
                    h.write_bool(false);
                }
                h.write_i64(spacing_q);
                h.write_i64(line_width_q);
                let hash = h.finish();

                let key = CanonicalDefKey::HatchPattern {
                    style: *style,
                    fg: *fg,
                    bg: *bg,
                    spacing_q,
                    line_width_q,
                };

                let style_copy = *style;
                let fg_copy = *fg;
                let bg_copy = *bg;
                self.intern_with_builder(DefKind::Pattern, hash, key, move |id| {
                    build_hatch_pattern_svg(id, style_copy, fg_copy, bg_copy, sp, lw, p, minify)
                })
            }
            PatternDef::ImageTile {
                image_def_id,
                tile_width,
                tile_height,
                mode,
                opacity,
                transform,
            } => {
                let tw = if tile_width.is_finite() && *tile_width > 0.0 {
                    *tile_width
                } else {
                    1.0
                };
                let th = if tile_height.is_finite() && *tile_height > 0.0 {
                    *tile_height
                } else {
                    1.0
                };
                let tile_w = quantize_scaled(tw, p).unwrap_or(100);
                let tile_h = quantize_scaled(th, p).unwrap_or(100);
                let op_clamped = if opacity.is_finite() {
                    opacity.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let opacity_bp = (op_clamped * 10_000.0).round() as i32;
                let c_tx = CanonicalTransform::from_transform(*transform, p);

                let mut h = Fnv1aHasher::new();
                h.write_u8(4);
                h.write_str(image_def_id);
                h.write_i64(tile_w);
                h.write_i64(tile_h);
                h.write_u8(image_fill_mode_tag(*mode));
                h.write_i32(opacity_bp);
                if let Some(t) = c_tx {
                    h.write_bool(true);
                    t.hash_into(&mut h);
                } else {
                    h.write_bool(false);
                }
                let hash = h.finish();

                let key = CanonicalDefKey::ImageTilePattern {
                    image_def_id: image_def_id.clone(),
                    tile_w,
                    tile_h,
                    mode: *mode,
                    opacity_bp,
                    transform: c_tx,
                };

                let img_id = image_def_id.clone();
                let tx_opt = *transform;
                self.intern_with_builder(DefKind::Pattern, hash, key, move |id| {
                    let mut out = String::with_capacity(160);
                    out.push_str("<pattern id=\"");
                    out.push_str(id);
                    out.push_str("\" patternUnits=\"userSpaceOnUse\" width=\"");
                    write_compact_number(&mut out, tw, p);
                    out.push_str("\" height=\"");
                    write_compact_number(&mut out, th, p);
                    out.push('"');
                    if let Some(m) = tx_opt
                        && !m.is_identity()
                    {
                        out.push_str(" patternTransform=\"");
                        write_compact_transform(&mut out, &m, p);
                        out.push('"');
                    }
                    out.push_str("><use href=\"#");
                    out.push_str(&img_id);
                    out.push('"');
                    if opacity_bp < 10_000 {
                        out.push_str(" opacity=\"");
                        write_compact_number(&mut out, f64::from(op_clamped), 3);
                        out.push('"');
                    }
                    out.push_str("/></pattern>");
                    out
                })
            }
            PatternDef::CustomVector {
                width,
                height,
                view_box,
                inner_svg,
            } => {
                let w = if width.is_finite() && *width > 0.0 {
                    *width
                } else {
                    1.0
                };
                let h_val = if height.is_finite() && *height > 0.0 {
                    *height
                } else {
                    1.0
                };
                let wq = quantize_scaled(w, p).unwrap_or(100);
                let hq = quantize_scaled(h_val, p).unwrap_or(100);
                let vb_q = view_box.map(|r| {
                    [
                        quantize_scaled(r.x, p).unwrap_or(0),
                        quantize_scaled(r.y, p).unwrap_or(0),
                        quantize_scaled(r.width, p).unwrap_or(0),
                        quantize_scaled(r.height, p).unwrap_or(0),
                    ]
                });

                let mut hasher = Fnv1aHasher::new();
                hasher.write_u8(5);
                hasher.write_i64(wq);
                hasher.write_i64(hq);
                if let Some(vb) = vb_q {
                    hasher.write_bool(true);
                    for v in vb {
                        hasher.write_i64(v);
                    }
                } else {
                    hasher.write_bool(false);
                }
                hasher.write_str(inner_svg);
                let hash = hasher.finish();

                let key = CanonicalDefKey::CustomPattern {
                    width: wq,
                    height: hq,
                    view_box: vb_q,
                    inner_svg: inner_svg.clone(),
                };

                let vb_copy = *view_box;
                let inner_copy = inner_svg.clone();
                self.intern_with_builder(DefKind::Pattern, hash, key, move |id| {
                    let mut out = String::with_capacity(96 + inner_copy.len());
                    out.push_str("<pattern id=\"");
                    out.push_str(id);
                    out.push_str("\" patternUnits=\"userSpaceOnUse\" width=\"");
                    write_compact_number(&mut out, w, p);
                    out.push_str("\" height=\"");
                    write_compact_number(&mut out, h_val, p);
                    out.push('"');
                    if let Some(vb) = vb_copy {
                        out.push_str(" viewBox=\"");
                        write_compact_number(&mut out, vb.x, p);
                        out.push(' ');
                        write_compact_number(&mut out, vb.y, p);
                        out.push(' ');
                        write_compact_number(&mut out, vb.width, p);
                        out.push(' ');
                        write_compact_number(&mut out, vb.height, p);
                        out.push('"');
                    }
                    out.push('>');
                    out.push_str(&inner_copy);
                    out.push_str("</pattern>");
                    out
                })
            }
        }
    }

    /// Intern or deduplicate a `<clipPath>` for any Paint IR v2 [`ClipShape`].
    pub fn intern_clip_path(&mut self, shape: &ClipShape) -> DefRef {
        let p = self.precision;
        match shape {
            ClipShape::Rect(r) => {
                let x = quantize_scaled(r.x, p).unwrap_or(0);
                let y = quantize_scaled(r.y, p).unwrap_or(0);
                let w = quantize_scaled(r.width.max(0.0), p).unwrap_or(0);
                let h_val = quantize_scaled(r.height.max(0.0), p).unwrap_or(0);

                let mut hasher = Fnv1aHasher::new();
                hasher.write_u8(6);
                hasher.write_i64(x);
                hasher.write_i64(y);
                hasher.write_i64(w);
                hasher.write_i64(h_val);
                let hash = hasher.finish();

                let key = CanonicalDefKey::ClipRect { x, y, w, h: h_val };
                let rect = *r;
                self.intern_with_builder(DefKind::ClipPath, hash, key, move |id| {
                    let mut out = String::with_capacity(96);
                    out.push_str("<clipPath id=\"");
                    out.push_str(id);
                    out.push_str("\"><rect x=\"");
                    write_compact_number(&mut out, rect.x, p);
                    out.push_str("\" y=\"");
                    write_compact_number(&mut out, rect.y, p);
                    out.push_str("\" width=\"");
                    write_compact_number(&mut out, rect.width.max(0.0), p);
                    out.push_str("\" height=\"");
                    write_compact_number(&mut out, rect.height.max(0.0), p);
                    out.push_str("\"/></clipPath>");
                    out
                })
            }
            ClipShape::RoundedRect { rect, rx, ry } => {
                let x = quantize_scaled(rect.x, p).unwrap_or(0);
                let y = quantize_scaled(rect.y, p).unwrap_or(0);
                let w = quantize_scaled(rect.width.max(0.0), p).unwrap_or(0);
                let h_val = quantize_scaled(rect.height.max(0.0), p).unwrap_or(0);
                let rx_q = quantize_scaled(rx.max(0.0), p).unwrap_or(0);
                let ry_q = quantize_scaled(ry.max(0.0), p).unwrap_or(0);

                let mut hasher = Fnv1aHasher::new();
                hasher.write_u8(7);
                hasher.write_i64(x);
                hasher.write_i64(y);
                hasher.write_i64(w);
                hasher.write_i64(h_val);
                hasher.write_i64(rx_q);
                hasher.write_i64(ry_q);
                let hash = hasher.finish();

                let key = CanonicalDefKey::ClipRoundedRect {
                    x,
                    y,
                    w,
                    h: h_val,
                    rx: rx_q,
                    ry: ry_q,
                };
                let r_copy = *rect;
                let rx_val = rx.max(0.0);
                let ry_val = ry.max(0.0);
                self.intern_with_builder(DefKind::ClipPath, hash, key, move |id| {
                    let mut out = String::with_capacity(112);
                    out.push_str("<clipPath id=\"");
                    out.push_str(id);
                    out.push_str("\"><rect x=\"");
                    write_compact_number(&mut out, r_copy.x, p);
                    out.push_str("\" y=\"");
                    write_compact_number(&mut out, r_copy.y, p);
                    out.push_str("\" width=\"");
                    write_compact_number(&mut out, r_copy.width.max(0.0), p);
                    out.push_str("\" height=\"");
                    write_compact_number(&mut out, r_copy.height.max(0.0), p);
                    out.push_str("\" rx=\"");
                    write_compact_number(&mut out, rx_val, p);
                    if ry_q != rx_q {
                        out.push_str("\" ry=\"");
                        write_compact_number(&mut out, ry_val, p);
                    }
                    out.push_str("\"/></clipPath>");
                    out
                })
            }
            ClipShape::VectorPath { path, fill_rule } => {
                let compact_d = self.path_encoder.encode_vector_path(path);
                let mut hasher = Fnv1aHasher::new();
                hasher.write_u8(8);
                hasher.write_u8(u8::from(*fill_rule == FillRule::EvenOdd));
                hasher.write_str(&compact_d);
                let hash = hasher.finish();

                let key = CanonicalDefKey::ClipPath {
                    compact_d: compact_d.clone(),
                    fill_rule: *fill_rule,
                };
                let fr = *fill_rule;
                self.intern_with_builder(DefKind::ClipPath, hash, key, move |id| {
                    let mut out = String::with_capacity(56 + compact_d.len());
                    out.push_str("<clipPath id=\"");
                    out.push_str(id);
                    out.push_str("\"><path d=\"");
                    out.push_str(&compact_d);
                    out.push('"');
                    if fr == FillRule::EvenOdd {
                        out.push_str(" clip-rule=\"evenodd\"");
                    }
                    out.push_str("/></clipPath>");
                    out
                })
            }
        }
    }

    /// Intern or deduplicate an SVG `<mask>` definition.
    pub fn intern_mask(&mut self, def: &MaskDef) -> DefRef {
        let p = self.precision;
        let minify = self.minify;
        let bounds_q = def.bounds.map(|r| {
            [
                quantize_scaled(r.x, p).unwrap_or(0),
                quantize_scaled(r.y, p).unwrap_or(0),
                quantize_scaled(r.width.max(0.0), p).unwrap_or(0),
                quantize_scaled(r.height.max(0.0), p).unwrap_or(0),
            ]
        });

        let mut body = String::with_capacity(def.primitives.len() * 64);
        for prim in &def.primitives {
            match prim {
                MaskPrimitive::Rect { rect, fill } => {
                    body.push_str("<rect x=\"");
                    write_compact_number(&mut body, rect.x, p);
                    body.push_str("\" y=\"");
                    write_compact_number(&mut body, rect.y, p);
                    body.push_str("\" width=\"");
                    write_compact_number(&mut body, rect.width.max(0.0), p);
                    body.push_str("\" height=\"");
                    write_compact_number(&mut body, rect.height.max(0.0), p);
                    body.push_str("\" fill=\"");
                    write_compact_hex_rgb(&mut body, fill.r, fill.g, fill.b, minify);
                    body.push('"');
                    if fill.a < 255 {
                        body.push_str(" fill-opacity=\"");
                        write_compact_number(&mut body, f64::from(fill.a) / 255.0, 3);
                        body.push('"');
                    }
                    body.push_str("/>");
                }
                MaskPrimitive::RoundedRect { rect, rx, ry, fill } => {
                    body.push_str("<rect x=\"");
                    write_compact_number(&mut body, rect.x, p);
                    body.push_str("\" y=\"");
                    write_compact_number(&mut body, rect.y, p);
                    body.push_str("\" width=\"");
                    write_compact_number(&mut body, rect.width.max(0.0), p);
                    body.push_str("\" height=\"");
                    write_compact_number(&mut body, rect.height.max(0.0), p);
                    body.push_str("\" rx=\"");
                    write_compact_number(&mut body, rx.max(0.0), p);
                    body.push_str("\" ry=\"");
                    write_compact_number(&mut body, ry.max(0.0), p);
                    body.push_str("\" fill=\"");
                    write_compact_hex_rgb(&mut body, fill.r, fill.g, fill.b, minify);
                    body.push('"');
                    if fill.a < 255 {
                        body.push_str(" fill-opacity=\"");
                        write_compact_number(&mut body, f64::from(fill.a) / 255.0, 3);
                        body.push('"');
                    }
                    body.push_str("/>");
                }
                MaskPrimitive::Ellipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                } => {
                    body.push_str("<ellipse cx=\"");
                    write_compact_number(&mut body, *cx, p);
                    body.push_str("\" cy=\"");
                    write_compact_number(&mut body, *cy, p);
                    body.push_str("\" rx=\"");
                    write_compact_number(&mut body, rx.max(0.0), p);
                    body.push_str("\" ry=\"");
                    write_compact_number(&mut body, ry.max(0.0), p);
                    body.push_str("\" fill=\"");
                    write_compact_hex_rgb(&mut body, fill.r, fill.g, fill.b, minify);
                    body.push('"');
                    if fill.a < 255 {
                        body.push_str(" fill-opacity=\"");
                        write_compact_number(&mut body, f64::from(fill.a) / 255.0, 3);
                        body.push('"');
                    }
                    body.push_str("/>");
                }
                MaskPrimitive::Path { d, fill, fill_rule } => {
                    body.push_str("<path d=\"");
                    write_xml_attr(&mut body, d);
                    body.push_str("\" fill=\"");
                    write_compact_hex_rgb(&mut body, fill.r, fill.g, fill.b, minify);
                    body.push('"');
                    if fill.a < 255 {
                        body.push_str(" fill-opacity=\"");
                        write_compact_number(&mut body, f64::from(fill.a) / 255.0, 3);
                        body.push('"');
                    }
                    if *fill_rule == FillRule::EvenOdd {
                        body.push_str(" fill-rule=\"evenodd\"");
                    }
                    body.push_str("/>");
                }
                MaskPrimitive::GradientRect {
                    rect,
                    gradient_def_id,
                } => {
                    body.push_str("<rect x=\"");
                    write_compact_number(&mut body, rect.x, p);
                    body.push_str("\" y=\"");
                    write_compact_number(&mut body, rect.y, p);
                    body.push_str("\" width=\"");
                    write_compact_number(&mut body, rect.width.max(0.0), p);
                    body.push_str("\" height=\"");
                    write_compact_number(&mut body, rect.height.max(0.0), p);
                    body.push_str("\" fill=\"url(#");
                    write_xml_attr(&mut body, gradient_def_id);
                    body.push_str(")\"/>");
                }
            }
        }

        let mut hasher = Fnv1aHasher::new();
        hasher.write_u8(9);
        if let Some(b) = bounds_q {
            hasher.write_bool(true);
            for v in b {
                hasher.write_i64(v);
            }
        } else {
            hasher.write_bool(false);
        }
        hasher.write_u8(u8::from(def.mask_units == MaskUnits::ObjectBoundingBox));
        hasher.write_u8(u8::from(def.content_units == MaskUnits::ObjectBoundingBox));
        hasher.write_u8(u8::from(def.mask_type == MaskType::Alpha));
        hasher.write_str(&body);
        let hash = hasher.finish();

        let key = CanonicalDefKey::Mask {
            bounds: bounds_q,
            mask_units: def.mask_units,
            content_units: def.content_units,
            mask_type: def.mask_type,
            serialized_body: body.clone(),
        };

        let bounds_opt = def.bounds;
        let mask_units = def.mask_units;
        let content_units = def.content_units;
        let mask_type = def.mask_type;
        self.intern_with_builder(DefKind::Mask, hash, key, move |id| {
            let mut out = String::with_capacity(96 + body.len());
            out.push_str("<mask id=\"");
            out.push_str(id);
            out.push('"');
            if mask_units != MaskUnits::ObjectBoundingBox {
                out.push_str(" maskUnits=\"");
                out.push_str(mask_units.svg_attr());
                out.push('"');
            }
            if content_units != MaskUnits::UserSpaceOnUse {
                out.push_str(" maskContentUnits=\"");
                out.push_str(content_units.svg_attr());
                out.push('"');
            }
            if mask_type != MaskType::Luminance {
                out.push_str(" style=\"mask-type:");
                out.push_str(mask_type.css_value());
                out.push('"');
            }
            if let Some(r) = bounds_opt {
                out.push_str(" x=\"");
                write_compact_number(&mut out, r.x, p);
                out.push_str("\" y=\"");
                write_compact_number(&mut out, r.y, p);
                out.push_str("\" width=\"");
                write_compact_number(&mut out, r.width.max(0.0), p);
                out.push_str("\" height=\"");
                write_compact_number(&mut out, r.height.max(0.0), p);
                out.push('"');
            }
            out.push('>');
            out.push_str(&body);
            out.push_str("</mask>");
            out
        })
    }

    /// Intern or deduplicate an SVG `<filter>` (drop-shadow, Gaussian blur, color matrix,
    /// Hancom image effect, or composite filter chain).
    pub fn intern_filter(&mut self, def: &FilterDef) -> DefRef {
        let p = self.precision;
        let minify = self.minify;
        let body = build_filter_inner_xml(def, p, minify);

        let mut hasher = Fnv1aHasher::new();
        hasher.write_u8(10);
        hasher.write_str(&body);
        let hash = hasher.finish();

        let key = CanonicalDefKey::Filter {
            serialized_body: body.clone(),
        };

        self.intern_with_builder(DefKind::Filter, hash, key, move |id| {
            let mut out = String::with_capacity(48 + body.len());
            out.push_str("<filter id=\"");
            out.push_str(id);
            out.push_str("\">");
            out.push_str(&body);
            out.push_str("</filter>");
            out
        })
    }

    /// Intern an SVG `<filter>` for a non-trivial Hancom [`ImageEffectSpec`], returning `None`
    /// when the effect is a no-op (`RealPic` with neutral brightness/contrast/alpha and no watermark).
    pub fn intern_image_effect_filter(&mut self, effect: &ImageEffectSpec) -> Option<DefRef> {
        let is_noop = effect.kind == ImageEffectKind::RealPic
            && effect.brightness == 0
            && effect.contrast == 0
            && effect.alpha == 255
            && !effect.watermark;
        if is_noop {
            return None;
        }
        Some(self.intern_filter(&FilterDef::ImageEffect(*effect)))
    }

    /// Intern or deduplicate an embedded base64 `<image>` asset in `<defs>` so repeated
    /// images across a page or multi-page export share a single base64 payload.
    pub fn intern_image_asset(&mut self, def: &ImageAssetDef) -> DefRef {
        let p = self.precision;
        let w = if def.width.is_finite() && def.width > 0.0 {
            def.width
        } else {
            1.0
        };
        let h_val = if def.height.is_finite() && def.height > 0.0 {
            def.height
        } else {
            1.0
        };
        let wq = quantize_scaled(w, p).unwrap_or(100);
        let hq = quantize_scaled(h_val, p).unwrap_or(100);
        let mime = sanitize_image_mime(&def.mime);
        let b64 = def.data_base64.trim();
        let par = if def.preserve_aspect_ratio.is_empty() {
            "none"
        } else {
            def.preserve_aspect_ratio.as_str()
        };

        let mut hasher = Fnv1aHasher::new();
        hasher.write_u8(11);
        hasher.write_str(mime);
        hasher.write_str(b64);
        hasher.write_i64(wq);
        hasher.write_i64(hq);
        hasher.write_str(par);
        let hash = hasher.finish();

        let key = CanonicalDefKey::ImageAsset {
            mime: mime.to_string(),
            data_base64: b64.to_string(),
            width: wq,
            height: hq,
            preserve_aspect_ratio: par.to_string(),
        };

        let mime_owned = mime.to_string();
        let b64_owned = b64.to_string();
        let par_owned = par.to_string();
        self.intern_with_builder(DefKind::ImageAsset, hash, key, move |id| {
            let mut out = String::with_capacity(96 + mime_owned.len() + b64_owned.len());
            out.push_str("<image id=\"");
            out.push_str(id);
            out.push_str("\" width=\"");
            write_compact_number(&mut out, w, p);
            out.push_str("\" height=\"");
            write_compact_number(&mut out, h_val, p);
            out.push_str("\" preserveAspectRatio=\"");
            write_xml_attr(&mut out, &par_owned);
            out.push_str("\" href=\"data:");
            write_xml_attr(&mut out, &mime_owned);
            out.push_str(";base64,");
            write_xml_attr(&mut out, &b64_owned);
            out.push_str("\"/>");
            out
        })
    }

    /// Convenience helper to intern a base64 image directly from `(mime, data_base64, width, height)`.
    pub fn intern_image_base64(
        &mut self,
        mime: &str,
        data_base64: &str,
        width: f64,
        height: f64,
    ) -> DefRef {
        self.intern_image_asset(&ImageAssetDef {
            mime: mime.to_string(),
            data_base64: data_base64.to_string(),
            width,
            height,
            preserve_aspect_ratio: "none".to_string(),
        })
    }

    /// Intern an image stored inside a Paint IR v2 [`ResourceArena`] by [`ImageResourceId`].
    pub fn intern_arena_image(
        &mut self,
        resource_id: ImageResourceId,
        arena: &ResourceArena,
        fallback_w: f64,
        fallback_h: f64,
    ) -> Option<DefRef> {
        let res = arena.get_image(resource_id)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&res.data);
        let w = res.width_px.map_or(fallback_w, f64::from);
        let h = res.height_px.map_or(fallback_h, f64::from);
        Some(self.intern_image_base64(&res.mime, &encoded, w, h))
    }

    /// Resolve a Paint IR v2 [`PaintBrush`] into either a solid color or a deduplicated `<defs>` URL.
    pub fn intern_brush(
        &mut self,
        brush: &PaintBrush,
        arena: &ResourceArena,
        bounds: Option<RectPx>,
    ) -> BrushRef {
        match brush {
            PaintBrush::Solid(color) => {
                if color.a == 0 {
                    BrushRef::None
                } else {
                    BrushRef::Solid(*color)
                }
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                if stops.is_empty() {
                    return BrushRef::None;
                }
                let def_ref = self.intern_linear_gradient(&LinearGradientDef {
                    x0: *x0,
                    y0: *y0,
                    x1: *x1,
                    y1: *y1,
                    user_space: true,
                    stops: stops.clone(),
                    spread: *spread,
                    transform: None,
                });
                BrushRef::DefUrl {
                    def_id: def_ref.id,
                    kind: DefKind::LinearGradient,
                }
            }
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                spread,
            } => {
                if stops.is_empty() {
                    return BrushRef::None;
                }
                let def_ref = self.intern_radial_gradient(&RadialGradientDef {
                    cx: *cx,
                    cy: *cy,
                    r: *r,
                    fx: *fx,
                    fy: *fy,
                    user_space: true,
                    stops: stops.clone(),
                    spread: *spread,
                    transform: None,
                });
                BrushRef::DefUrl {
                    def_id: def_ref.id,
                    kind: DefKind::RadialGradient,
                }
            }
            PaintBrush::ConicalGradient {
                cx,
                cy,
                start_angle,
                stops,
            } => {
                // SVG 2.0 lacks native conical gradients; project to a deterministic radial gradient
                // centered at (cx, cy) when a non-lowered scene is passed directly.
                if stops.is_empty() {
                    return BrushRef::None;
                }
                let radius = bounds
                    .map_or(100.0, |b| b.width.hypot(b.height) * 0.5)
                    .max(1.0);
                let tx = if start_angle.abs() > 1e-6 {
                    Some(Transform2D::rotate_around(*start_angle, *cx, *cy))
                } else {
                    None
                };
                let def_ref = self.intern_radial_gradient(&RadialGradientDef {
                    cx: *cx,
                    cy: *cy,
                    r: radius,
                    fx: *cx,
                    fy: *cy,
                    user_space: true,
                    stops: stops.clone(),
                    spread: SpreadMode::Pad,
                    transform: tx,
                });
                BrushRef::DefUrl {
                    def_id: def_ref.id,
                    kind: DefKind::RadialGradient,
                }
            }
            PaintBrush::SquareGradient { rect, stops } => {
                if stops.is_empty() {
                    return BrushRef::None;
                }
                let cx = rect.x + rect.width * 0.5;
                let cy = rect.y + rect.height * 0.5;
                let r = (rect.width.max(rect.height) * 0.5).max(1.0);
                let def_ref = self.intern_radial_gradient(&RadialGradientDef {
                    cx,
                    cy,
                    r,
                    fx: cx,
                    fy: cy,
                    user_space: true,
                    stops: stops.clone(),
                    spread: SpreadMode::Pad,
                    transform: None,
                });
                BrushRef::DefUrl {
                    def_id: def_ref.id,
                    kind: DefKind::RadialGradient,
                }
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                let def_ref = self.intern_pattern(&PatternDef::Hatch {
                    style: *kind,
                    fg: *fg,
                    bg: *bg,
                    spacing_pt: *spacing_pt,
                    line_width_pt: *line_width_pt,
                });
                BrushRef::DefUrl {
                    def_id: def_ref.id,
                    kind: DefKind::Pattern,
                }
            }
            PaintBrush::ImagePattern {
                resource_id,
                mode,
                opacity,
                transform,
            } => {
                let (tw, th) =
                    bounds.map_or((64.0, 64.0), |b| (b.width.max(1.0), b.height.max(1.0)));
                let Some(img_ref) = self.intern_arena_image(*resource_id, arena, tw, th) else {
                    return BrushRef::None;
                };
                let tx = (!transform.is_identity()).then_some(*transform);
                let def_ref = self.intern_pattern(&PatternDef::ImageTile {
                    image_def_id: img_ref.id,
                    tile_width: tw,
                    tile_height: th,
                    mode: *mode,
                    opacity: *opacity,
                    transform: tx,
                });
                BrushRef::DefUrl {
                    def_id: def_ref.id,
                    kind: DefKind::Pattern,
                }
            }
        }
    }

    /// Emit all registered `<defs>` inner markup into `out` (without outer `<defs>` wrapper).
    pub fn emit_inner_defs(&self, out: &mut String, indent: usize) {
        for entry in &self.entries {
            if !self.minify {
                for _ in 0..indent {
                    out.push(' ');
                }
            }
            out.push_str(&entry.xml_body);
            if !self.minify {
                out.push('\n');
            }
        }
    }

    /// Stream all registered `<defs>` inner markup through an [`SvgChunkWriter`].
    pub fn stream_inner_defs<S: SvgChunkSink + ?Sized>(
        &self,
        writer: &mut SvgChunkWriter<'_, S>,
        indent: usize,
    ) -> Result<(), SvgStreamError> {
        let pad = if !self.minify && indent > 0 {
            " ".repeat(indent)
        } else {
            String::new()
        };
        for entry in &self.entries {
            if !pad.is_empty() {
                writer.push_str(&pad)?;
            }
            writer.push_str(&entry.xml_body)?;
            if !self.minify {
                writer.push_char('\n')?;
            }
        }
        Ok(())
    }
}

fn spread_tag(spread: SpreadMode) -> u8 {
    match spread {
        SpreadMode::Pad => 0,
        SpreadMode::Reflect => 1,
        SpreadMode::Repeat => 2,
    }
}

fn write_spread_attr(out: &mut String, spread: SpreadMode) {
    match spread {
        SpreadMode::Pad => {}
        SpreadMode::Reflect => out.push_str(" spreadMethod=\"reflect\""),
        SpreadMode::Repeat => out.push_str(" spreadMethod=\"repeat\""),
    }
}

fn write_gradient_stops(out: &mut String, stops: &[CanonicalStop], minify: bool) {
    for s in stops {
        let pct = f64::from(s.offset_bp) / 100.0;
        out.push_str("<stop offset=\"");
        write_compact_number(out, pct, 2);
        out.push_str("%\" stop-color=\"");
        write_compact_hex_rgb(out, s.color.r, s.color.g, s.color.b, minify);
        out.push('"');
        if s.color.a < 255 {
            out.push_str(" stop-opacity=\"");
            write_compact_number(out, f64::from(s.color.a) / 255.0, 3);
            out.push('"');
        }
        out.push_str("/>");
    }
}

fn hatch_tag(style: HatchStyle) -> u8 {
    match style {
        HatchStyle::Horizontal => 0,
        HatchStyle::Vertical => 1,
        HatchStyle::BackSlash => 2,
        HatchStyle::Slash => 3,
        HatchStyle::Cross => 4,
        HatchStyle::CrossDiagonal => 5,
    }
}

fn image_fill_mode_tag(mode: ImageFillMode) -> u8 {
    match mode {
        ImageFillMode::TileAll => 0,
        ImageFillMode::TileHorzTop => 1,
        ImageFillMode::TileHorzBottom => 2,
        ImageFillMode::TileVertLeft => 3,
        ImageFillMode::TileVertRight => 4,
        ImageFillMode::Total => 5,
        ImageFillMode::Zoom => 6,
        ImageFillMode::Center => 7,
        ImageFillMode::CenterTop => 8,
        ImageFillMode::CenterBottom => 9,
        ImageFillMode::LeftCenter => 10,
        ImageFillMode::LeftTop => 11,
        ImageFillMode::LeftBottom => 12,
        ImageFillMode::RightCenter => 13,
        ImageFillMode::RightTop => 14,
        ImageFillMode::RightBottom => 15,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_hatch_pattern_svg(
    id: &str,
    style: HatchStyle,
    fg: PaintColor,
    bg: Option<PaintColor>,
    spacing: f64,
    line_width: f64,
    precision: u8,
    minify: bool,
) -> String {
    let half = spacing * 0.5;
    let mut out = String::with_capacity(220);
    out.push_str("<pattern id=\"");
    out.push_str(id);
    out.push_str("\" width=\"");
    write_compact_number(&mut out, spacing, precision);
    out.push_str("\" height=\"");
    write_compact_number(&mut out, spacing, precision);
    out.push_str("\" patternUnits=\"userSpaceOnUse\">");

    if let Some(bg_col) = bg
        && bg_col.a > 0
    {
        out.push_str("<rect width=\"");
        write_compact_number(&mut out, spacing, precision);
        out.push_str("\" height=\"");
        write_compact_number(&mut out, spacing, precision);
        out.push_str("\" fill=\"");
        write_compact_hex_rgb(&mut out, bg_col.r, bg_col.g, bg_col.b, minify);
        out.push('"');
        if bg_col.a < 255 {
            out.push_str(" fill-opacity=\"");
            write_compact_number(&mut out, f64::from(bg_col.a) / 255.0, 3);
            out.push('"');
        }
        out.push_str("/>");
    }

    let mut d = String::with_capacity(64);
    match style {
        HatchStyle::Horizontal => {
            d.push('M');
            d.push('0');
            d.push(' ');
            write_compact_number(&mut d, half, precision);
            d.push('H');
            write_compact_number(&mut d, spacing, precision);
        }
        HatchStyle::Vertical => {
            d.push('M');
            write_compact_number(&mut d, half, precision);
            d.push_str(" 0V");
            write_compact_number(&mut d, spacing, precision);
        }
        HatchStyle::Slash => {
            d.push_str("M0 0L");
            write_compact_number(&mut d, spacing, precision);
            d.push(' ');
            write_compact_number(&mut d, spacing, precision);
        }
        HatchStyle::BackSlash => {
            d.push_str("M0 ");
            write_compact_number(&mut d, spacing, precision);
            d.push('L');
            write_compact_number(&mut d, spacing, precision);
            d.push_str(" 0");
        }
        HatchStyle::Cross => {
            d.push_str("M0 ");
            write_compact_number(&mut d, half, precision);
            d.push('H');
            write_compact_number(&mut d, spacing, precision);
            d.push('M');
            write_compact_number(&mut d, half, precision);
            d.push_str(" 0V");
            write_compact_number(&mut d, spacing, precision);
        }
        HatchStyle::CrossDiagonal => {
            d.push_str("M0 0L");
            write_compact_number(&mut d, spacing, precision);
            d.push(' ');
            write_compact_number(&mut d, spacing, precision);
            d.push_str("M0 ");
            write_compact_number(&mut d, spacing, precision);
            d.push('L');
            write_compact_number(&mut d, spacing, precision);
            d.push_str(" 0");
        }
    }

    out.push_str("<path d=\"");
    out.push_str(&d);
    out.push_str("\" fill=\"none\" stroke=\"");
    write_compact_hex_rgb(&mut out, fg.r, fg.g, fg.b, minify);
    out.push_str("\" stroke-width=\"");
    write_compact_number(&mut out, line_width, precision);
    out.push('"');
    if fg.a < 255 {
        out.push_str(" stroke-opacity=\"");
        write_compact_number(&mut out, f64::from(fg.a) / 255.0, 3);
        out.push('"');
    }
    out.push_str("/></pattern>");
    out
}

fn write_filter_primitive_xml(
    out: &mut String,
    prim: &FilterPrimitive,
    precision: u8,
    minify: bool,
) {
    match prim {
        FilterPrimitive::DropShadow {
            dx,
            dy,
            std_dev,
            color,
        } => {
            out.push_str("<feDropShadow dx=\"");
            write_compact_number(out, *dx, precision);
            out.push_str("\" dy=\"");
            write_compact_number(out, *dy, precision);
            out.push_str("\" stdDeviation=\"");
            write_compact_number(out, std_dev.max(0.0), precision);
            out.push_str("\" flood-color=\"");
            write_compact_hex_rgb(out, color.r, color.g, color.b, minify);
            out.push('"');
            if color.a < 255 {
                out.push_str(" flood-opacity=\"");
                write_compact_number(out, f64::from(color.a) / 255.0, 3);
                out.push('"');
            }
            out.push_str("/>");
        }
        FilterPrimitive::GaussianBlur {
            std_dev_x,
            std_dev_y,
        } => {
            let sx = std_dev_x.max(0.0);
            let sy = std_dev_y.max(0.0);
            out.push_str("<feGaussianBlur stdDeviation=\"");
            write_compact_number(out, sx, precision);
            if (sx - sy).abs() > 1e-6 {
                out.push(' ');
                write_compact_number(out, sy, precision);
            }
            out.push_str("\"/>");
        }
        FilterPrimitive::ColorMatrix { values } => {
            out.push_str("<feColorMatrix type=\"matrix\" values=\"");
            for (idx, &v) in values.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                write_compact_number(out, v, precision.clamp(3, MAX_PRECISION));
            }
            out.push_str("\"/>");
        }
        FilterPrimitive::Saturate { amount } => {
            out.push_str("<feColorMatrix type=\"saturate\" values=\"");
            write_compact_number(out, amount.max(0.0), precision.clamp(3, MAX_PRECISION));
            out.push_str("\"/>");
        }
        FilterPrimitive::BrightnessContrast { slope, intercept } => {
            out.push_str("<feComponentTransfer>");
            for channel in ["feFuncR", "feFuncG", "feFuncB"] {
                out.push('<');
                out.push_str(channel);
                out.push_str(" type=\"linear\" slope=\"");
                write_compact_number(out, *slope, 3);
                out.push_str("\" intercept=\"");
                write_compact_number(out, *intercept, 3);
                out.push_str("\"/>");
            }
            out.push_str("</feComponentTransfer>");
        }
        FilterPrimitive::OpacityTransfer { alpha } => {
            out.push_str("<feComponentTransfer><feFuncA type=\"linear\" slope=\"");
            write_compact_number(out, alpha.clamp(0.0, 1.0), 3);
            out.push_str("\"/></feComponentTransfer>");
        }
    }
}

fn build_filter_inner_xml(def: &FilterDef, precision: u8, minify: bool) -> String {
    let mut out = String::with_capacity(160);
    match def {
        FilterDef::DropShadow {
            dx,
            dy,
            std_dev,
            color,
        } => {
            write_filter_primitive_xml(
                &mut out,
                &FilterPrimitive::DropShadow {
                    dx: *dx,
                    dy: *dy,
                    std_dev: *std_dev,
                    color: *color,
                },
                precision,
                minify,
            );
        }
        FilterDef::GaussianBlur {
            std_dev_x,
            std_dev_y,
        } => {
            write_filter_primitive_xml(
                &mut out,
                &FilterPrimitive::GaussianBlur {
                    std_dev_x: *std_dev_x,
                    std_dev_y: *std_dev_y,
                },
                precision,
                minify,
            );
        }
        FilterDef::ColorMatrix { values } => {
            write_filter_primitive_xml(
                &mut out,
                &FilterPrimitive::ColorMatrix { values: *values },
                precision,
                minify,
            );
        }
        FilterDef::ImageEffect(spec) => {
            match spec.kind {
                ImageEffectKind::RealPic => {}
                ImageEffectKind::GrayScale => {
                    write_filter_primitive_xml(
                        &mut out,
                        &FilterPrimitive::Saturate { amount: 0.0 },
                        precision,
                        minify,
                    );
                }
                ImageEffectKind::BlackWhite => {
                    // Luminance grayscale followed by high-contrast threshold ramp.
                    write_filter_primitive_xml(
                        &mut out,
                        &FilterPrimitive::Saturate { amount: 0.0 },
                        precision,
                        minify,
                    );
                    out.push_str("<feComponentTransfer>");
                    for ch in ["feFuncR", "feFuncG", "feFuncB"] {
                        out.push('<');
                        out.push_str(ch);
                        out.push_str(" type=\"discrete\" tableValues=\"0 1\"/>");
                    }
                    out.push_str("</feComponentTransfer>");
                }
                ImageEffectKind::Pattern8x8 => {
                    write_filter_primitive_xml(
                        &mut out,
                        &FilterPrimitive::Saturate { amount: 0.2 },
                        precision,
                        minify,
                    );
                }
            }
            if spec.watermark || spec.brightness != 0 || spec.contrast != 0 {
                let mut slope = 1.0 + f64::from(spec.contrast) / 100.0;
                let mut intercept = f64::from(spec.brightness) / 100.0 + 0.5 * (1.0 - slope);
                if spec.watermark {
                    // Hancom washout watermark boosts lightness and softens contrast.
                    slope *= 0.35;
                    intercept += 0.55;
                }
                write_filter_primitive_xml(
                    &mut out,
                    &FilterPrimitive::BrightnessContrast {
                        slope: slope.clamp(0.05, 4.0),
                        intercept: intercept.clamp(-1.0, 1.0),
                    },
                    precision,
                    minify,
                );
            }
            if spec.alpha < 255 {
                write_filter_primitive_xml(
                    &mut out,
                    &FilterPrimitive::OpacityTransfer {
                        alpha: f64::from(spec.alpha) / 255.0,
                    },
                    precision,
                    minify,
                );
            }
        }
        FilterDef::Composite { primitives } => {
            for prim in primitives {
                write_filter_primitive_xml(&mut out, prim, precision, minify);
            }
        }
    }
    out
}

fn sanitize_image_mime(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.starts_with("image/") && !trimmed.contains(';') && !trimmed.contains('"') {
        trimmed
    } else {
        "image/png"
    }
}
