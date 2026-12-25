//! Pure-Rust Latin + CJK/Hangul TrueType Auto-Hinter.
//!
//! Implements a complete, deterministic, zero-`unsafe` auto-hinting pipeline
//! inspired by FreeType's AF-Latin and AF-CJK/Hangul hinting models:
//!
//! 1. **Script & Box Classification**: distinguishes Latin (x-height, cap-height,
//!    baseline, descender blue-zones) from Hangul/CJK (em-square top/bottom/left/right
//!    box zones and Hangul central vertical & horizontal split alignment zones).
//! 2. **Blue-Zone Calibration & Overshoot Suppression**: aligns flat and round
//!    extrema (`H`/`O`, `x`/`o`, `한`/`글`) to pixel grid lines, suppressing sub-pixel
//!    round overshoots below the overshoot cutoff size (`< 0.75 px`).
//! 3. **Axis Segment & Edge Extraction**: walks cyclic contours to extract
//!    near-horizontal and near-vertical runs, classifies flat vs. round extrema,
//!    and clusters co-linear segments into topological edges.
//! 4. **Stem Pairing & Grid Snapping**: pairs opposing ink-facing edges into
//!    horizontal and vertical stems, snaps blue-linked edges first, enforces minimum
//!    stem contrast (`>= 1.0 px` or configured floor), applies subtle stem darkening
//!    at small ppem, equalizes CJK/Hangul parallel stroke spacing, and preserves
//!    strict monotonic edge ordering.
//! 5. **Contour-Local IUP (Interpolate Untouched Points)**: linearly interpolates
//!    non-stem points between cyclic touched neighbors (with endpoint clamping to
//!    prevent curve overshoot spikes).

use super::{
    GlyphBounds, GlyphOutline, GlyphRasterConfig, HintedOutline, HintingMode, OutlineContour,
    OutlinePoint, Point2D, WindingDirection,
};

// ============================================================================
// 1. Script Profile & Unicode Classification
// ============================================================================

/// Script-aware hinting profile governing blue-zone selection and stem regularization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScriptHintProfile {
    /// Automatically infer Latin vs. CJK/Hangul from outline geometry.
    #[default]
    Auto,
    /// Latin / Greek / Cyrillic typographic metrics (baseline, x-height, cap-height, descender).
    Latin,
    /// Korean Hangul syllabic blocks (square-box bounds + central vertical & horizontal stems).
    Hangul,
    /// CJK Unified Ideographs / Hanja (dense horizontal/vertical parallel strokes inside em-square).
    CjkIdeograph,
    /// Japanese Hiragana / Katakana (square-box bounds with softer horizontal regularization).
    CjkKana,
}

impl ScriptHintProfile {
    /// Returns `true` if this profile uses CJK/Hangul square-box hinting rules.
    #[inline]
    pub const fn is_cjk_family(self) -> bool {
        matches!(self, Self::Hangul | Self::CjkIdeograph | Self::CjkKana)
    }
}

/// Classify a Unicode scalar value into its appropriate [`ScriptHintProfile`].
pub fn classify_char_script_hint(ch: char) -> ScriptHintProfile {
    let cp = ch as u32;
    if (0xAC00..=0xD7A3).contains(&cp)
        || (0x1100..=0x11FF).contains(&cp)
        || (0x3130..=0x318F).contains(&cp)
        || (0xA960..=0xA97F).contains(&cp)
        || (0xD7B0..=0xD7FF).contains(&cp)
    {
        ScriptHintProfile::Hangul
    } else if (0x4E00..=0x9FFF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x20000..=0x2FA1F).contains(&cp)
    {
        ScriptHintProfile::CjkIdeograph
    } else if (0x3040..=0x30FF).contains(&cp) || (0x31F0..=0x31FF).contains(&cp) {
        ScriptHintProfile::CjkKana
    } else {
        ScriptHintProfile::Latin
    }
}

/// Heuristically infer whether an untagged [`GlyphOutline`] belongs to Latin or CJK/Hangul
/// based on em-square fill ratio, aspect ratio, contour multiplicity, and horizontal/vertical stroke count.
pub fn infer_script_from_outline(outline: &GlyphOutline) -> ScriptHintProfile {
    let bounds = outline.bounds();
    if !bounds.is_valid() {
        return ScriptHintProfile::Latin;
    }
    let upem = f64::from(outline.units_per_em.max(1));
    let w_ratio = bounds.width() / upem;
    let h_ratio = bounds.height() / upem;
    let adv_ratio = outline.advance_width / upem;
    let contour_count = outline.contours.len();

    // CJK/Hangul glyphs typically occupy a square advance (~0.85..=1.15 em) and have
    // nearly square bounding boxes covering >= 68% of the em-square in both axes.
    let near_square_advance = (0.85..=1.18).contains(&adv_ratio);
    let near_square_bbox =
        w_ratio >= 0.65 && h_ratio >= 0.65 && (w_ratio / h_ratio.max(1e-6) - 1.0).abs() <= 0.35;

    if near_square_advance && near_square_bbox {
        if contour_count >= 5 {
            ScriptHintProfile::CjkIdeograph
        } else if contour_count >= 2 || outline.total_point_count() >= 18 {
            ScriptHintProfile::Hangul
        } else {
            ScriptHintProfile::CjkKana
        }
    } else if w_ratio >= 0.72 && h_ratio >= 0.72 && contour_count >= 3 {
        ScriptHintProfile::Hangul
    } else {
        ScriptHintProfile::Latin
    }
}

// ============================================================================
// 2. Blue Zones & Square-Box Alignment Calibrators
// ============================================================================

/// Semantic role of a blue-zone alignment band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlueZoneKind {
    // Latin vertical (Y-axis) blue zones
    LatinCapHeight,
    LatinXHeight,
    LatinBaseline,
    LatinDescender,
    LatinAscender,
    LatinFigureTop,
    // CJK / Hangul horizontal (Y-axis) square-box zones
    CjkTopBox,
    CjkBottomBox,
    HangulMiddleHorizontal,
    HangulJongseongBase,
    // CJK / Hangul vertical (X-axis) square-box & symmetry zones
    CjkLeftBox,
    CjkRightBox,
    HangulCenterVertical,
}

impl BlueZoneKind {
    /// Returns `true` if this zone constrains Y coordinates (horizontal strokes).
    #[inline]
    pub const fn is_horizontal_band(self) -> bool {
        !matches!(
            self,
            Self::CjkLeftBox | Self::CjkRightBox | Self::HangulCenterVertical
        )
    }

    /// Returns `true` if this zone represents an upper/right boundary where overshoots protrude outward positively.
    #[inline]
    pub const fn is_upper_boundary(self) -> bool {
        matches!(
            self,
            Self::LatinCapHeight
                | Self::LatinXHeight
                | Self::LatinAscender
                | Self::LatinFigureTop
                | Self::CjkTopBox
                | Self::CjkRightBox
        )
    }
}

/// Single blue-zone alignment band spanning `[ref_pos, shoot_pos]` in design units,
/// along with its pixel-fitted target coordinate at the active `ppem`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlueZone {
    pub kind: BlueZoneKind,
    /// Flat reference coordinate in design units (e.g., top of `'H'` or `'x'`).
    pub ref_pos: f64,
    /// Round overshoot coordinate in design units (e.g., top of `'O'` or `'o'`).
    pub shoot_pos: f64,
    /// Scaled reference position in pixels prior to grid rounding.
    pub scaled_ref: f64,
    /// Scaled overshoot position in pixels prior to grid rounding.
    pub scaled_shoot: f64,
    /// Grid-fitted reference position in pixels.
    pub fitted_ref: f64,
    /// Grid-fitted overshoot position in pixels (equals `fitted_ref` when overshoot is suppressed).
    pub fitted_shoot: f64,
    /// Matching tolerance band in design units around `[min(ref, shoot), max(ref, shoot)]`.
    pub fuzz_design_units: f64,
    /// `true` when sub-pixel overshoot was suppressed to match the flat reference pixel line.
    pub overshoot_suppressed: bool,
}

impl BlueZone {
    /// Construct an unscaled blue zone in design units.
    pub fn new(kind: BlueZoneKind, ref_pos: f64, shoot_pos: f64, fuzz_design_units: f64) -> Self {
        Self {
            kind,
            ref_pos,
            shoot_pos,
            scaled_ref: 0.0,
            scaled_shoot: 0.0,
            fitted_ref: 0.0,
            fitted_shoot: 0.0,
            fuzz_design_units: fuzz_design_units.abs(),
            overshoot_suppressed: false,
        }
    }

    /// Scale and grid-fit this blue zone for a given `scale = ppem / upem` and `grid_step` (typically `1.0`).
    pub fn fit_for_scale(&mut self, scale: f64, grid_step: f64, overshoot_threshold_px: f64) {
        self.scaled_ref = self.ref_pos * scale;
        self.scaled_shoot = self.shoot_pos * scale;
        let step = if grid_step > 1e-6 { grid_step } else { 1.0 };

        // Baseline always anchors cleanly to 0.0 when ref_pos == 0.0.
        self.fitted_ref = quantize_to_grid(self.scaled_ref, step);

        let delta = self.scaled_shoot - self.scaled_ref;
        if delta.abs() < overshoot_threshold_px {
            self.fitted_shoot = self.fitted_ref;
            self.overshoot_suppressed = true;
        } else {
            let rounded_delta = quantize_to_grid(delta, step);
            // Guarantee non-zero overshoot protrusion when unsuppressed.
            let final_delta = if rounded_delta.abs() < step * 0.5 {
                delta.signum() * step
            } else {
                rounded_delta
            };
            self.fitted_shoot = self.fitted_ref + final_delta;
            self.overshoot_suppressed = false;
        }
    }

    /// Check whether a pixel-space coordinate `pos_px` falls inside this blue zone's capture band.
    /// Returns the fitted pixel target coordinate if matched.
    pub fn match_pixel_pos(&self, pos_px: f64, scale: f64, is_round_edge: bool) -> Option<f64> {
        let fuzz_px = (self.fuzz_design_units * scale).max(0.28);
        let lo = self.scaled_ref.min(self.scaled_shoot) - fuzz_px;
        let hi = self.scaled_ref.max(self.scaled_shoot) + fuzz_px;
        if pos_px >= lo && pos_px <= hi {
            if is_round_edge {
                Some(self.fitted_shoot)
            } else {
                Some(self.fitted_ref)
            }
        } else {
            None
        }
    }
}

/// Complete calibrated collection of blue zones for a script family.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BlueZoneSet {
    pub profile: ScriptHintProfile,
    pub units_per_em: u16,
    pub zones: Vec<BlueZone>,
    /// Overshoot suppression cutoff in pixels (FreeType default: `0.75 px`).
    pub overshoot_cutoff_px: f64,
}

impl BlueZoneSet {
    /// Return a copy of this blue-zone set scaled and grid-fitted for `scale` and `grid_step`.
    pub fn fitted(&self, scale: f64, h_grid_step: f64, v_grid_step: f64) -> Self {
        let mut out = self.clone();
        let cutoff = if self.overshoot_cutoff_px > 0.0 {
            self.overshoot_cutoff_px
        } else {
            0.75
        };
        for zone in &mut out.zones {
            let step = if zone.kind.is_horizontal_band() {
                v_grid_step
            } else {
                h_grid_step
            };
            if step > 0.0 {
                zone.fit_for_scale(scale, step, cutoff);
            }
        }
        out
    }

    /// Look up the best-matching blue zone for an edge along either the horizontal (Y) or vertical (X) band.
    pub fn match_edge(
        &self,
        pos_px: f64,
        scale: f64,
        horizontal_band: bool,
        is_round: bool,
    ) -> Option<(BlueZoneKind, f64, bool)> {
        let mut best: Option<(f64, BlueZoneKind, f64, bool)> = None;
        for zone in &self.zones {
            if zone.kind.is_horizontal_band() != horizontal_band {
                continue;
            }
            if let Some(target) = zone.match_pixel_pos(pos_px, scale, is_round) {
                let ref_dist = (pos_px - zone.scaled_ref).abs();
                let better = match best {
                    None => true,
                    Some((best_d, ..)) => ref_dist < best_d,
                };
                if better {
                    best = Some((ref_dist, zone.kind, target, zone.overshoot_suppressed));
                }
            }
        }
        best.map(|(_, kind, target, suppressed)| (kind, target, suppressed))
    }
}

/// Record of a blue zone alignment applied during hinting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlueZoneApplication {
    pub kind: BlueZoneKind,
    pub original_pos_px: f64,
    pub snapped_pos_px: f64,
    pub overshoot_suppressed: bool,
    pub is_round_edge: bool,
}

/// Calibrator constructing Latin typographic blue zones (cap-height, x-height, baseline, descender, ascender).
pub struct LatinBlueZoneCalibrator;

impl LatinBlueZoneCalibrator {
    /// Build standard Latin blue zones from design-space font metrics.
    pub fn from_font_metrics(
        units_per_em: u16,
        ascender: f64,
        descender: f64,
        cap_height: f64,
        x_height: f64,
    ) -> BlueZoneSet {
        let upem = f64::from(units_per_em.max(1));
        let overshoot = (upem * 0.015).round(); // ~15 units @ 1000 upem, ~31 @ 2048 upem
        let fuzz = (upem * 0.024).max(16.0);

        let zones = vec![
            BlueZone::new(
                BlueZoneKind::LatinCapHeight,
                cap_height,
                cap_height + overshoot,
                fuzz,
            ),
            BlueZone::new(
                BlueZoneKind::LatinXHeight,
                x_height,
                x_height + overshoot,
                fuzz,
            ),
            BlueZone::new(BlueZoneKind::LatinBaseline, 0.0, -overshoot, fuzz),
            BlueZone::new(
                BlueZoneKind::LatinDescender,
                descender,
                descender - overshoot,
                fuzz,
            ),
            BlueZone::new(
                BlueZoneKind::LatinAscender,
                ascender,
                ascender + overshoot * 0.75,
                fuzz,
            ),
        ];

        BlueZoneSet {
            profile: ScriptHintProfile::Latin,
            units_per_em: units_per_em.max(1),
            zones,
            overshoot_cutoff_px: 0.75,
        }
    }

    /// Build default Latin blue zones from `units_per_em` alone using standard typographic proportions.
    pub fn default_for_upem(units_per_em: u16) -> BlueZoneSet {
        let upem = f64::from(units_per_em.max(1));
        Self::from_font_metrics(
            units_per_em,
            (upem * 0.80).round(),
            -(upem * 0.20).round(),
            (upem * 0.72).round(),
            (upem * 0.52).round(),
        )
    }

    /// Calibrate Latin blue zones directly from reference glyph outlines (`flat_cap` e.g. `'H'`,
    /// `round_cap` e.g. `'O'`, `flat_x` e.g. `'x'`, `round_x` e.g. `'o'`, `descender` e.g. `'p'`).
    pub fn from_reference_outlines(
        units_per_em: u16,
        flat_cap: Option<&GlyphOutline>,
        round_cap: Option<&GlyphOutline>,
        flat_x: Option<&GlyphOutline>,
        round_x: Option<&GlyphOutline>,
        descender_glyph: Option<&GlyphOutline>,
    ) -> BlueZoneSet {
        let upem = f64::from(units_per_em.max(1));
        let fuzz = (upem * 0.024).max(16.0);
        let default_overshoot = (upem * 0.015).round();

        let cap_ref = flat_cap
            .map(GlyphOutline::bounds)
            .filter(GlyphBounds::is_valid)
            .map(|b| b.y_max)
            .unwrap_or_else(|| (upem * 0.72).round());
        let cap_shoot = round_cap
            .map(GlyphOutline::bounds)
            .filter(GlyphBounds::is_valid)
            .map(|b| b.y_max)
            .unwrap_or(cap_ref + default_overshoot);

        let x_ref = flat_x
            .map(GlyphOutline::bounds)
            .filter(GlyphBounds::is_valid)
            .map(|b| b.y_max)
            .unwrap_or_else(|| (upem * 0.52).round());
        let x_shoot = round_x
            .map(GlyphOutline::bounds)
            .filter(GlyphBounds::is_valid)
            .map(|b| b.y_max)
            .unwrap_or(x_ref + default_overshoot);

        let base_ref = flat_cap
            .or(flat_x)
            .map(GlyphOutline::bounds)
            .filter(GlyphBounds::is_valid)
            .map(|b| b.y_min)
            .unwrap_or(0.0);
        let base_shoot = round_cap
            .or(round_x)
            .map(GlyphOutline::bounds)
            .filter(GlyphBounds::is_valid)
            .map(|b| b.y_min)
            .unwrap_or(base_ref - default_overshoot);

        let desc_ref = descender_glyph
            .map(GlyphOutline::bounds)
            .filter(GlyphBounds::is_valid)
            .map(|b| b.y_min)
            .unwrap_or_else(|| -(upem * 0.20).round());

        let zones = vec![
            BlueZone::new(BlueZoneKind::LatinCapHeight, cap_ref, cap_shoot, fuzz),
            BlueZone::new(BlueZoneKind::LatinXHeight, x_ref, x_shoot, fuzz),
            BlueZone::new(BlueZoneKind::LatinBaseline, base_ref, base_shoot, fuzz),
            BlueZone::new(
                BlueZoneKind::LatinDescender,
                desc_ref,
                desc_ref - default_overshoot,
                fuzz,
            ),
        ];

        BlueZoneSet {
            profile: ScriptHintProfile::Latin,
            units_per_em: units_per_em.max(1),
            zones,
            overshoot_cutoff_px: 0.75,
        }
    }
}

/// Calibrator constructing CJK & Hangul square-box alignment zones (top/bottom horizontal strokes,
/// left/right em-square box edges, Hangul middle split, and central vertical stem).
pub struct CjkHangulZoneCalibrator;

impl CjkHangulZoneCalibrator {
    /// Build CJK/Hangul square-box blue zones from design-space font metrics.
    pub fn from_font_metrics(units_per_em: u16, ascender: f64, descender: f64) -> BlueZoneSet {
        let upem = f64::from(units_per_em.max(1));
        let fuzz = (upem * 0.032).max(20.0);
        let top_box = (ascender - upem * 0.04).round();
        let bottom_box = (descender + upem * 0.06).round();
        let middle_h = (bottom_box + (top_box - bottom_box) * 0.45).round();
        let jongseong_base = (bottom_box + (top_box - bottom_box) * 0.22).round();
        let left_box = (upem * 0.08).round();
        let right_box = (upem * 0.92).round();
        let center_v = (upem * 0.50).round();

        let zones = vec![
            BlueZone::new(
                BlueZoneKind::CjkTopBox,
                top_box,
                top_box + upem * 0.012,
                fuzz,
            ),
            BlueZone::new(
                BlueZoneKind::CjkBottomBox,
                bottom_box,
                bottom_box - upem * 0.012,
                fuzz,
            ),
            BlueZone::new(
                BlueZoneKind::HangulMiddleHorizontal,
                middle_h,
                middle_h,
                fuzz * 0.7,
            ),
            BlueZone::new(
                BlueZoneKind::HangulJongseongBase,
                jongseong_base,
                jongseong_base,
                fuzz * 0.7,
            ),
            BlueZone::new(BlueZoneKind::CjkLeftBox, left_box, left_box, fuzz),
            BlueZone::new(BlueZoneKind::CjkRightBox, right_box, right_box, fuzz),
            BlueZone::new(
                BlueZoneKind::HangulCenterVertical,
                center_v,
                center_v,
                fuzz * 0.7,
            ),
        ];

        BlueZoneSet {
            profile: ScriptHintProfile::Hangul,
            units_per_em: units_per_em.max(1),
            zones,
            overshoot_cutoff_px: 0.75,
        }
    }

    /// Build default CJK/Hangul square-box alignment zones for `units_per_em`.
    pub fn default_for_upem(units_per_em: u16) -> BlueZoneSet {
        let upem = f64::from(units_per_em.max(1));
        Self::from_font_metrics(units_per_em, (upem * 0.88).round(), -(upem * 0.12).round())
    }

    /// Calibrate CJK/Hangul box zones directly from sample Hangul/Hanja outlines (e.g. `'한'`, `'글'`, `'國'`).
    pub fn from_reference_outlines(units_per_em: u16, samples: &[&GlyphOutline]) -> BlueZoneSet {
        let mut y_tops = Vec::new();
        let mut y_bots = Vec::new();
        let mut x_lefts = Vec::new();
        let mut x_rights = Vec::new();
        for g in samples {
            let b = g.bounds();
            if b.is_valid() {
                y_tops.push(b.y_max);
                y_bots.push(b.y_min);
                x_lefts.push(b.x_min);
                x_rights.push(b.x_max);
            }
        }
        if y_tops.is_empty() {
            return Self::default_for_upem(units_per_em);
        }
        let top = median_slice(&mut y_tops);
        let bot = median_slice(&mut y_bots);
        let left = median_slice(&mut x_lefts);
        let right = median_slice(&mut x_rights);
        let upem = f64::from(units_per_em.max(1));
        let fuzz = (upem * 0.032).max(20.0);

        let zones = vec![
            BlueZone::new(BlueZoneKind::CjkTopBox, top, top + upem * 0.01, fuzz),
            BlueZone::new(BlueZoneKind::CjkBottomBox, bot, bot - upem * 0.01, fuzz),
            BlueZone::new(
                BlueZoneKind::HangulMiddleHorizontal,
                bot + (top - bot) * 0.45,
                bot + (top - bot) * 0.45,
                fuzz * 0.7,
            ),
            BlueZone::new(BlueZoneKind::CjkLeftBox, left, left, fuzz),
            BlueZone::new(BlueZoneKind::CjkRightBox, right, right, fuzz),
            BlueZone::new(
                BlueZoneKind::HangulCenterVertical,
                0.5 * (left + right),
                0.5 * (left + right),
                fuzz * 0.7,
            ),
        ];

        BlueZoneSet {
            profile: ScriptHintProfile::Hangul,
            units_per_em: units_per_em.max(1),
            zones,
            overshoot_cutoff_px: 0.75,
        }
    }
}

// ============================================================================
// 3. Axis Segments, Edges & Stems
// ============================================================================

/// Cardinal travel direction of an extracted contour segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SegmentDirection {
    /// Positive X direction (`dx > 0`, horizontal stroke).
    Right,
    /// Negative X direction (`dx < 0`, horizontal stroke).
    Left,
    /// Positive Y direction (`dy > 0`, vertical stroke).
    Up,
    /// Negative Y direction (`dy < 0`, vertical stroke).
    Down,
}

impl SegmentDirection {
    /// Returns the opposite cardinal direction.
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Right => Self::Left,
            Self::Left => Self::Right,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }
}

/// Orientation of a detected glyph stem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StemOrientation {
    /// Horizontal stroke (snaps Y coordinates of top and bottom edges).
    Horizontal,
    /// Vertical stroke (snaps X coordinates of left and right edges).
    Vertical,
}

/// Near-horizontal or near-vertical run of contour points extracted during hinting analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisSegment {
    pub contour_idx: usize,
    pub point_indices: Vec<usize>,
    /// Coordinate along the snapped axis (Y for horizontal stems, X for vertical stems) in pixels.
    pub major_pos: f64,
    /// Minimum extent along the perpendicular axis in pixels.
    pub minor_min: f64,
    /// Maximum extent along the perpendicular axis in pixels.
    pub minor_max: f64,
    pub direction: SegmentDirection,
    /// `true` if this segment belongs to a curved extremum (off-curve neighbors).
    pub is_round: bool,
    /// Winding sign of the owning contour (`+1` CCW, `-1` CW).
    pub contour_winding_sign: f64,
}

impl AxisSegment {
    #[inline]
    pub fn span_len(&self) -> f64 {
        (self.minor_max - self.minor_min).max(0.0)
    }

    /// Compute 1D overlap length along the perpendicular axis with another segment.
    #[inline]
    pub fn minor_overlap(&self, other: &Self) -> f64 {
        let lo = self.minor_min.max(other.minor_min);
        let hi = self.minor_max.min(other.minor_max);
        (hi - lo).max(0.0)
    }
}

/// Topological cluster of co-linear [`AxisSegment`]s snapped together as one edge.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisEdge {
    pub orientation: StemOrientation,
    pub orig_pos: f64,
    pub snapped_pos: f64,
    pub direction: SegmentDirection,
    pub is_round: bool,
    pub is_snapped: bool,
    pub blue_zone: Option<BlueZoneKind>,
    pub blue_overshoot_suppressed: bool,
    pub minor_min: f64,
    pub minor_max: f64,
    pub total_span: f64,
    pub contour_winding_sign: f64,
    /// `(contour_idx, point_idx)` pairs anchored to this edge.
    pub points: Vec<(usize, usize)>,
}

impl AxisEdge {
    #[inline]
    pub fn minor_overlap(&self, other: &Self) -> f64 {
        let lo = self.minor_min.max(other.minor_min);
        let hi = self.minor_max.min(other.minor_max);
        (hi - lo).max(0.0)
    }
}

/// Paired opposite-direction edges representing a single ink stroke stem.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectedStem {
    pub orientation: StemOrientation,
    pub edge_a_idx: usize,
    pub edge_b_idx: usize,
    /// Original lower-coordinate edge position in pixels.
    pub orig_edge_a: f64,
    /// Original higher-coordinate edge position in pixels.
    pub orig_edge_b: f64,
    /// Grid-fitted lower-coordinate edge position in pixels.
    pub snapped_edge_a: f64,
    /// Grid-fitted higher-coordinate edge position in pixels.
    pub snapped_edge_b: f64,
    /// Unhinted stem width in pixels (`orig_edge_b - orig_edge_a`).
    pub orig_width: f64,
    /// Hinted stem width in pixels (`snapped_edge_b - snapped_edge_a`, enforced `>= min_stem_width_px`).
    pub snapped_width: f64,
    /// Whether at least one edge of this stem was anchored by a blue zone.
    pub is_blue_aligned: bool,
    /// Whether this stem is a short serif flange rather than a primary body stem.
    pub is_serif: bool,
    /// Perpendicular overlap length between the two paired edges in pixels.
    pub overlap_length: f64,
    /// Contour points belonging to edge A.
    pub point_indices_a: Vec<(usize, usize)>,
    /// Contour points belonging to edge B.
    pub point_indices_b: Vec<(usize, usize)>,
}

/// Reference standard stem thicknesses (in pixels) used to regularize stroke weights.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StandardStemWidths {
    pub horizontal_px: f64,
    pub vertical_px: f64,
}

impl StandardStemWidths {
    /// Estimate default standard stem widths from `ppem` and script profile.
    pub fn default_for_ppem(ppem: f64, profile: ScriptHintProfile) -> Self {
        let ratio = if profile.is_cjk_family() {
            0.072
        } else {
            0.088
        };
        let v = (ppem * ratio).max(1.0);
        let h = (ppem * ratio * 0.92).max(1.0);
        Self {
            horizontal_px: h,
            vertical_px: v,
        }
    }
}

/// Optional font-wide metrics passed to [`AutoHinter`] for precise blue-zone & stem calibration.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoHintMetrics {
    pub latin_zones: BlueZoneSet,
    pub cjk_zones: BlueZoneSet,
    pub std_stem_h_design: Option<f64>,
    pub std_stem_v_design: Option<f64>,
}

impl AutoHintMetrics {
    /// Construct default metrics for a given `units_per_em`.
    pub fn default_for_upem(units_per_em: u16) -> Self {
        Self {
            latin_zones: LatinBlueZoneCalibrator::default_for_upem(units_per_em),
            cjk_zones: CjkHangulZoneCalibrator::default_for_upem(units_per_em),
            std_stem_h_design: None,
            std_stem_v_design: None,
        }
    }
}

// ============================================================================
// 4. AutoHinter Implementation
// ============================================================================

/// Pure-Rust Latin + CJK/Hangul auto-hinter engine.
#[derive(Debug, Clone, Default)]
pub struct AutoHinter {
    latin_zones: Option<BlueZoneSet>,
    cjk_zones: Option<BlueZoneSet>,
    std_stem_h_design: Option<f64>,
    std_stem_v_design: Option<f64>,
}

impl AutoHinter {
    /// Create a fresh auto-hinter with on-demand default blue zones.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an auto-hinter pre-loaded with calibrated Latin blue zones.
    pub fn with_latin_zones(latin_zones: BlueZoneSet) -> Self {
        Self {
            latin_zones: Some(latin_zones),
            cjk_zones: None,
            std_stem_h_design: None,
            std_stem_v_design: None,
        }
    }

    /// Create an auto-hinter pre-loaded with calibrated CJK/Hangul alignment zones.
    pub fn with_cjk_zones(cjk_zones: BlueZoneSet) -> Self {
        Self {
            latin_zones: None,
            cjk_zones: Some(cjk_zones),
            std_stem_h_design: None,
            std_stem_v_design: None,
        }
    }

    /// Configure calibrated Latin blue zones.
    pub fn set_latin_blue_zones(&mut self, zones: BlueZoneSet) {
        self.latin_zones = Some(zones);
    }

    /// Configure calibrated CJK/Hangul square-box zones.
    pub fn set_cjk_blue_zones(&mut self, zones: BlueZoneSet) {
        self.cjk_zones = Some(zones);
    }

    /// Configure explicit standard horizontal and vertical stem thicknesses in design units.
    pub fn set_standard_stems_design(&mut self, horizontal: f64, vertical: f64) {
        self.std_stem_h_design = Some(horizontal.abs());
        self.std_stem_v_design = Some(vertical.abs());
    }

    /// Grid-fit `outline` (given in font design units) according to `config`.
    pub fn hint_outline(
        &self,
        outline: &GlyphOutline,
        config: &GlyphRasterConfig,
    ) -> HintedOutline {
        let upem = if outline.units_per_em > 0 {
            outline.units_per_em
        } else {
            config.units_per_em.max(1)
        };
        let scale = config.ppem / f64::from(upem);
        let original_px = outline.scaled(scale, scale);

        let resolved_profile = match config.script_hint {
            ScriptHintProfile::Auto => infer_script_from_outline(outline),
            explicit => explicit,
        };

        // Fast path: HintingMode::None or empty glyph.
        if config.hinting_mode == HintingMode::None || original_px.is_empty() {
            let shifted = if config.subpixel_shift_x != 0.0 || config.subpixel_shift_y != 0.0 {
                original_px.translated(config.subpixel_shift_x, config.subpixel_shift_y)
            } else {
                original_px.clone()
            };
            let adv = shifted.advance_width;
            let lsb = shifted.left_side_bearing;
            return HintedOutline {
                outline: shifted,
                original_outline: original_px,
                mode: config.hinting_mode,
                ppem: config.ppem,
                script_profile: resolved_profile,
                detected_h_stems: Vec::new(),
                detected_v_stems: Vec::new(),
                blue_zones_applied: Vec::new(),
                hinted_advance_width: adv,
                hinted_lsb: lsb,
                metrics_delta_x: 0.0,
                metrics_delta_y: 0.0,
            };
        }

        // Resolve blue-zone set for active script profile and scale it to pixel space.
        let base_zones = if resolved_profile.is_cjk_family() {
            self.cjk_zones
                .clone()
                .unwrap_or_else(|| CjkHangulZoneCalibrator::default_for_upem(upem))
        } else {
            self.latin_zones
                .clone()
                .unwrap_or_else(|| LatinBlueZoneCalibrator::default_for_upem(upem))
        };

        let v_step = config.hinting_mode.vertical_grid_step();
        let h_step = config.hinting_mode.horizontal_grid_step();
        let fitted_zones = if config.enable_blue_zones {
            Some(base_zones.fitted(scale, h_step.max(1.0), v_step.max(1.0)))
        } else {
            None
        };

        let std_stems = StandardStemWidths {
            horizontal_px: self
                .std_stem_h_design
                .map(|v| (v * scale).max(config.min_stem_width_px))
                .unwrap_or_else(|| {
                    StandardStemWidths::default_for_ppem(config.ppem, resolved_profile)
                        .horizontal_px
                }),
            vertical_px: self
                .std_stem_v_design
                .map(|v| (v * scale).max(config.min_stem_width_px))
                .unwrap_or_else(|| {
                    StandardStemWidths::default_for_ppem(config.ppem, resolved_profile).vertical_px
                }),
        };

        let mut hinted = original_px.clone();
        let mut blue_apps = Vec::new();

        // --------------------------------------------------------------------
        // Pass 1: Vertical (Y-axis) Hinting — horizontal stems & Y blue zones
        // --------------------------------------------------------------------
        let mut detected_h_stems = Vec::new();
        let mut metrics_delta_y = 0.0;

        if config.hinting_mode.uses_vertical_hinting() {
            let h_segs = extract_axis_segments(&original_px, StemOrientation::Horizontal);
            let mut h_edges =
                cluster_segments_into_edges(&h_segs, StemOrientation::Horizontal, 0.35);

            // Apply Y blue zones to matching edges.
            if let Some(ref zones) = fitted_zones {
                for edge in &mut h_edges {
                    if let Some((kind, target, suppressed)) =
                        zones.match_edge(edge.orig_pos, scale, true, edge.is_round)
                    {
                        edge.blue_zone = Some(kind);
                        edge.blue_overshoot_suppressed = suppressed;
                        edge.snapped_pos = target;
                        edge.is_snapped = true;
                        blue_apps.push(BlueZoneApplication {
                            kind,
                            original_pos_px: edge.orig_pos,
                            snapped_pos_px: target,
                            overshoot_suppressed: suppressed,
                            is_round_edge: edge.is_round,
                        });
                    }
                }
            }

            detected_h_stems = pair_edges_into_stems(
                &h_edges,
                StemOrientation::Horizontal,
                config.ppem,
                resolved_profile,
            );

            let min_h_width = effective_min_stem_width(
                config.min_stem_width_px,
                v_step,
                config.ppem,
                config.enable_stem_darkening,
            );

            snap_stems_and_edges(
                &mut h_edges,
                &mut detected_h_stems,
                SnapAxisParams {
                    grid_step: v_step,
                    min_stem_width: min_h_width,
                    std_stem_width: std_stems.horizontal_px,
                    ppem: config.ppem,
                    slight_mode: config.hinting_mode == HintingMode::Slight,
                    cjk_regularize: resolved_profile.is_cjk_family(),
                },
            );

            // Compute average blue-zone Y shift for metric reporting.
            if !blue_apps.is_empty() {
                let sum: f64 = blue_apps
                    .iter()
                    .filter(|b| b.kind.is_horizontal_band())
                    .map(|b| b.snapped_pos_px - b.original_pos_px)
                    .sum();
                let cnt = blue_apps
                    .iter()
                    .filter(|b| b.kind.is_horizontal_band())
                    .count();
                if cnt > 0 {
                    metrics_delta_y = sum / (cnt as f64);
                }
            }

            apply_axis_edge_snaps_and_iup(&original_px, &mut hinted, &h_edges, true);
        }

        // --------------------------------------------------------------------
        // Pass 2: Horizontal (X-axis) Hinting — vertical stems & X box zones
        // --------------------------------------------------------------------
        let mut detected_v_stems = Vec::new();
        if config.hinting_mode.uses_horizontal_hinting() {
            let v_segs = extract_axis_segments(&original_px, StemOrientation::Vertical);
            let mut v_edges = cluster_segments_into_edges(&v_segs, StemOrientation::Vertical, 0.35);

            // Apply X blue/box zones (primarily for CJK/Hangul left/right/center alignment).
            if let Some(ref zones) = fitted_zones {
                for edge in &mut v_edges {
                    if let Some((kind, target, suppressed)) =
                        zones.match_edge(edge.orig_pos, scale, false, edge.is_round)
                    {
                        edge.blue_zone = Some(kind);
                        edge.blue_overshoot_suppressed = suppressed;
                        edge.snapped_pos = quantize_to_grid(target, h_step);
                        edge.is_snapped = true;
                        blue_apps.push(BlueZoneApplication {
                            kind,
                            original_pos_px: edge.orig_pos,
                            snapped_pos_px: edge.snapped_pos,
                            overshoot_suppressed: suppressed,
                            is_round_edge: edge.is_round,
                        });
                    }
                }
            }

            detected_v_stems = pair_edges_into_stems(
                &v_edges,
                StemOrientation::Vertical,
                config.ppem,
                resolved_profile,
            );

            let min_v_width = effective_min_stem_width(
                config.min_stem_width_px,
                h_step,
                config.ppem,
                config.enable_stem_darkening,
            );

            snap_stems_and_edges(
                &mut v_edges,
                &mut detected_v_stems,
                SnapAxisParams {
                    grid_step: h_step,
                    min_stem_width: min_v_width,
                    std_stem_width: std_stems.vertical_px,
                    ppem: config.ppem,
                    slight_mode: false,
                    cjk_regularize: resolved_profile.is_cjk_family(),
                },
            );

            apply_axis_edge_snaps_and_iup(&original_px, &mut hinted, &v_edges, false);
        }

        // Apply optional subpixel positioning shift after grid fitting.
        if config.subpixel_shift_x != 0.0 || config.subpixel_shift_y != 0.0 {
            hinted = hinted.translated(config.subpixel_shift_x, config.subpixel_shift_y);
        }

        // Compute hinted horizontal metrics (LSB and advance width).
        let (hinted_lsb, hinted_advance_width) = match config.hinting_mode {
            HintingMode::None | HintingMode::Slight | HintingMode::AutoLight => {
                // Light/Slight hinting preserves original fractional advance widths.
                (original_px.left_side_bearing, original_px.advance_width)
            }
            HintingMode::AutoFull => {
                let orig_b = original_px.bounds();
                let hint_b = hinted.bounds();
                let lsb_delta = if orig_b.is_valid() && hint_b.is_valid() {
                    hint_b.x_min - orig_b.x_min
                } else {
                    0.0
                };
                let rsb_delta = if orig_b.is_valid() && hint_b.is_valid() {
                    hint_b.x_max - orig_b.x_max
                } else {
                    0.0
                };
                let adjusted_adv = (original_px.advance_width + rsb_delta - lsb_delta).round();
                let final_adv = adjusted_adv.max(original_px.advance_width.round().max(1.0));
                let final_lsb = (original_px.left_side_bearing + lsb_delta).round();
                (final_lsb, final_adv)
            }
            HintingMode::SubpixelLcd => {
                // Subpixel LCD aligns to 1/3-pixel grid without warping advance width heavily.
                let q_adv = quantize_to_grid(original_px.advance_width, 1.0 / 3.0);
                let q_lsb = quantize_to_grid(original_px.left_side_bearing, 1.0 / 3.0);
                (q_lsb, q_adv)
            }
        };

        hinted.advance_width = hinted_advance_width;
        hinted.left_side_bearing = hinted_lsb;
        let metrics_delta_x = hinted_advance_width - original_px.advance_width;

        HintedOutline {
            outline: hinted,
            original_outline: original_px,
            mode: config.hinting_mode,
            ppem: config.ppem,
            script_profile: resolved_profile,
            detected_h_stems,
            detected_v_stems,
            blue_zones_applied: blue_apps,
            hinted_advance_width,
            hinted_lsb,
            metrics_delta_x,
            metrics_delta_y,
        }
    }
}

/// Convenience free function running [`AutoHinter`] with default blue zones.
pub fn hint_glyph_outline(outline: &GlyphOutline, config: &GlyphRasterConfig) -> HintedOutline {
    AutoHinter::default().hint_outline(outline, config)
}

// ============================================================================
// 5. Segment & Edge Extraction Helpers
// ============================================================================

/// Extract near-horizontal (for `Horizontal` stems) or near-vertical (for `Vertical` stems)
/// contour runs along with round-extremum metadata.
fn extract_axis_segments(outline: &GlyphOutline, orientation: StemOrientation) -> Vec<AxisSegment> {
    let mut segments = Vec::new();
    // Slope threshold: tangent angle within ~12° of axis (`|d_major| <= 0.22 * |d_minor|`).
    const AXIS_SLOPE_RATIO: f64 = 0.22;

    for (contour_idx, contour) in outline.contours.iter().enumerate() {
        let n = contour.points.len();
        if n < 2 {
            continue;
        }
        let winding_sign = match contour.winding() {
            WindingDirection::CounterClockwise => 1.0,
            WindingDirection::Clockwise => -1.0,
            WindingDirection::Degenerate => 1.0,
        };

        // Classify each edge `(i -> (i + 1) % n)` by its cardinal axis direction if axis-aligned.
        let mut edge_dirs: Vec<Option<SegmentDirection>> = Vec::with_capacity(n);
        for i in 0..n {
            let p0 = contour.points[i];
            let p1 = contour.points[(i + 1) % n];
            let dx = p1.x - p0.x;
            let dy = p1.y - p0.y;
            let dir = match orientation {
                StemOrientation::Horizontal => {
                    if dx.abs() > 1e-6 && dy.abs() <= dx.abs() * AXIS_SLOPE_RATIO {
                        Some(if dx > 0.0 {
                            SegmentDirection::Right
                        } else {
                            SegmentDirection::Left
                        })
                    } else {
                        None
                    }
                }
                StemOrientation::Vertical => {
                    if dy.abs() > 1e-6 && dx.abs() <= dy.abs() * AXIS_SLOPE_RATIO {
                        Some(if dy > 0.0 {
                            SegmentDirection::Up
                        } else {
                            SegmentDirection::Down
                        })
                    } else {
                        None
                    }
                }
            };
            edge_dirs.push(dir);
        }

        // Merge consecutive edges having the same cardinal direction (handling cyclic wrap-around).
        let mut visited = vec![false; n];
        // Prefer starting at a transition boundary so runs do not split across index 0.
        let start_offset = (0..n)
            .find(|&i| edge_dirs[i] != edge_dirs[(i + n - 1) % n])
            .unwrap_or(0);

        for step in 0..n {
            let idx = (start_offset + step) % n;
            if visited[idx] {
                continue;
            }
            let Some(dir) = edge_dirs[idx] else {
                visited[idx] = true;
                continue;
            };

            let mut run_points = Vec::new();
            run_points.push(idx);
            let mut cur = idx;
            while !visited[cur] && edge_dirs[cur] == Some(dir) {
                visited[cur] = true;
                let next = (cur + 1) % n;
                if !run_points.contains(&next) {
                    run_points.push(next);
                }
                cur = next;
            }

            if run_points.len() >= 2 {
                let seg = build_axis_segment(
                    contour_idx,
                    contour,
                    run_points,
                    orientation,
                    dir,
                    winding_sign,
                );
                if seg.span_len() > 0.05 {
                    segments.push(seg);
                }
            }
        }

        // Also detect isolated curved extrema (e.g., top/bottom of an 'O' or 'o' where no flat
        // horizontal edge exists, only a smooth quadratic extremum tangent).
        detect_round_extrema_segments(
            contour_idx,
            contour,
            orientation,
            winding_sign,
            &mut segments,
        );
    }

    segments
}

fn build_axis_segment(
    contour_idx: usize,
    contour: &OutlineContour,
    point_indices: Vec<usize>,
    orientation: StemOrientation,
    direction: SegmentDirection,
    contour_winding_sign: f64,
) -> AxisSegment {
    let mut major_sum = 0.0;
    let mut minor_min = f64::INFINITY;
    let mut minor_max = f64::NEG_INFINITY;
    let mut off_curve_count = 0usize;

    for &pi in &point_indices {
        let p = contour.points[pi];
        let (maj, min) = match orientation {
            StemOrientation::Horizontal => (p.y, p.x),
            StemOrientation::Vertical => (p.x, p.y),
        };
        major_sum += maj;
        if min < minor_min {
            minor_min = min;
        }
        if min > minor_max {
            minor_max = min;
        }
        if !p.on_curve {
            off_curve_count += 1;
        }
    }

    let major_pos = major_sum / (point_indices.len().max(1) as f64);
    let is_round = off_curve_count > 0;

    AxisSegment {
        contour_idx,
        point_indices,
        major_pos,
        minor_min,
        minor_max,
        direction,
        is_round,
        contour_winding_sign,
    }
}

/// Detect smooth curved extrema (where derivative along the snapped axis changes sign across
/// an on-curve point flanked by off-curve control points) so round letters (`O`, `o`, `ㅇ`)
/// align cleanly to blue zones and stem pairs.
fn detect_round_extrema_segments(
    contour_idx: usize,
    contour: &OutlineContour,
    orientation: StemOrientation,
    winding_sign: f64,
    out: &mut Vec<AxisSegment>,
) {
    let n = contour.points.len();
    if n < 3 {
        return;
    }

    for i in 0..n {
        let prev = contour.points[(i + n - 1) % n];
        let cur = contour.points[i];
        let next = contour.points[(i + 1) % n];

        // Curved extremum: either `cur` is on-curve with an off-curve neighbor, or `cur` is off-curve.
        if cur.on_curve && prev.on_curve && next.on_curve {
            continue;
        }

        let (maj_prev, min_prev) = match orientation {
            StemOrientation::Horizontal => (prev.y, prev.x),
            StemOrientation::Vertical => (prev.x, prev.y),
        };
        let (maj_cur, min_cur) = match orientation {
            StemOrientation::Horizontal => (cur.y, cur.x),
            StemOrientation::Vertical => (cur.x, cur.y),
        };
        let (maj_next, min_next) = match orientation {
            StemOrientation::Horizontal => (next.y, next.x),
            StemOrientation::Vertical => (next.x, next.y),
        };

        let is_local_max = maj_cur >= maj_prev
            && maj_cur >= maj_next
            && (maj_cur > maj_prev || maj_cur > maj_next);
        let is_local_min = maj_cur <= maj_prev
            && maj_cur <= maj_next
            && (maj_cur < maj_prev || maj_cur < maj_next);
        if !is_local_max && !is_local_min {
            continue;
        }

        // Avoid duplicating a point already captured in a flat run.
        let already_present = out
            .iter()
            .any(|seg| seg.contour_idx == contour_idx && seg.point_indices.contains(&i));
        if already_present {
            continue;
        }

        let d_minor = min_next - min_prev;
        if d_minor.abs() < 1e-6 {
            continue;
        }
        let direction = match orientation {
            StemOrientation::Horizontal => {
                if d_minor > 0.0 {
                    SegmentDirection::Right
                } else {
                    SegmentDirection::Left
                }
            }
            StemOrientation::Vertical => {
                if d_minor > 0.0 {
                    SegmentDirection::Up
                } else {
                    SegmentDirection::Down
                }
            }
        };

        // Include the on-curve extremum and any nearly-horizontal adjacent off-curve handles.
        let mut pts = vec![i];
        if !prev.on_curve && (maj_prev - maj_cur).abs() <= 0.15 {
            pts.push((i + n - 1) % n);
        }
        if !next.on_curve && (maj_next - maj_cur).abs() <= 0.15 {
            pts.push((i + 1) % n);
        }
        let span_pad = (d_minor.abs() * 0.25).max(0.25);

        out.push(AxisSegment {
            contour_idx,
            point_indices: pts,
            major_pos: maj_cur,
            minor_min: min_cur - span_pad,
            minor_max: min_cur + span_pad,
            direction,
            is_round: true,
            contour_winding_sign: winding_sign,
        });
    }
}

/// Cluster co-linear [`AxisSegment`]s having identical direction and major coordinate within
/// `merge_tol_px` into sorted topological [`AxisEdge`]s.
fn cluster_segments_into_edges(
    segments: &[AxisSegment],
    orientation: StemOrientation,
    merge_tol_px: f64,
) -> Vec<AxisEdge> {
    let mut sorted_indices: Vec<usize> = (0..segments.len()).collect();
    sorted_indices.sort_by(|&a, &b| {
        segments[a]
            .major_pos
            .total_cmp(&segments[b].major_pos)
            .then_with(|| a.cmp(&b))
    });

    let mut edges: Vec<AxisEdge> = Vec::new();
    for seg_idx in sorted_indices {
        let seg = &segments[seg_idx];
        let mut merged = false;
        for edge in &mut edges {
            if edge.direction == seg.direction
                && (edge.orig_pos - seg.major_pos).abs() <= merge_tol_px
            {
                let old_weight = edge.total_span.max(1e-3);
                let new_weight = seg.span_len().max(1e-3);
                let combined = old_weight + new_weight;
                edge.orig_pos =
                    (edge.orig_pos * old_weight + seg.major_pos * new_weight) / combined;
                edge.snapped_pos = edge.orig_pos;
                edge.total_span += seg.span_len();
                edge.minor_min = edge.minor_min.min(seg.minor_min);
                edge.minor_max = edge.minor_max.max(seg.minor_max);
                edge.is_round = edge.is_round && seg.is_round;
                for &pi in &seg.point_indices {
                    let pair = (seg.contour_idx, pi);
                    if !edge.points.contains(&pair) {
                        edge.points.push(pair);
                    }
                }
                merged = true;
                break;
            }
        }
        if !merged {
            let points = seg
                .point_indices
                .iter()
                .map(|&pi| (seg.contour_idx, pi))
                .collect();
            edges.push(AxisEdge {
                orientation,
                orig_pos: seg.major_pos,
                snapped_pos: seg.major_pos,
                direction: seg.direction,
                is_round: seg.is_round,
                is_snapped: false,
                blue_zone: None,
                blue_overshoot_suppressed: false,
                minor_min: seg.minor_min,
                minor_max: seg.minor_max,
                total_span: seg.span_len(),
                contour_winding_sign: seg.contour_winding_sign,
                points,
            });
        }
    }

    edges.sort_by(|a, b| a.orig_pos.total_cmp(&b.orig_pos));
    edges
}

// ============================================================================
// 6. Stem Pairing & Dark-Side Polarity Verification
// ============================================================================

/// Check whether two edges `(low_edge, high_edge)` enclose filled ink (dark side) rather than empty white space.
///
/// In Y-up coordinates:
/// - For a **CCW** contour (`winding_sign > 0`), the interior lies to the **LEFT** of the travel direction:
///   - Horizontal bottom edge travels `Right` (interior above, `+Y`); top edge travels `Left` (interior below, `-Y`).
///   - Vertical left edge travels `Down` (interior right, `+X`); right edge travels `Up` (interior left, `-X`).
/// - For a **CW** contour (`winding_sign < 0`), the interior lies to the **RIGHT** of the travel direction (all reversed).
fn pair_encloses_ink(low: &AxisEdge, high: &AxisEdge, orientation: StemOrientation) -> bool {
    if low.direction != high.direction.opposite() {
        return false;
    }

    // Check whether the lower edge faces upward/rightward into ink (`+major`) and
    // the higher edge faces downward/leftward into ink (`-major`).
    let low_faces_plus = edge_ink_side_sign(low, orientation) > 0.0;
    let high_faces_minus = edge_ink_side_sign(high, orientation) < 0.0;
    low_faces_plus && high_faces_minus
}

/// Returns `+1.0` if filled ink lies on the `+major` side of `edge`, or `-1.0` if ink lies on `-major`.
#[inline]
fn edge_ink_side_sign(edge: &AxisEdge, orientation: StemOrientation) -> f64 {
    // Tangent unit vector for each cardinal direction:
    // Right=(+1,0), Left=(-1,0), Up=(0,+1), Down=(0,-1).
    // For CCW (+1), left normal is (-ty, tx). For CW (-1), right normal is (ty, -tx) = -left_normal.
    let left_normal_major = match (orientation, edge.direction) {
        (StemOrientation::Horizontal, SegmentDirection::Right) => 1.0, // (-0, +1) -> +Y
        (StemOrientation::Horizontal, SegmentDirection::Left) => -1.0, // (-0, -1) -> -Y
        (StemOrientation::Vertical, SegmentDirection::Down) => 1.0,    // (-(-1), 0) -> +X
        (StemOrientation::Vertical, SegmentDirection::Up) => -1.0,     // (-(+1), 0) -> -X
        _ => 0.0,
    };
    left_normal_major * edge.contour_winding_sign
}

/// Pair opposite-direction [`AxisEdge`]s into ink stems using overlap, dark-side polarity,
/// and stroke thickness plausibility.
fn pair_edges_into_stems(
    edges: &[AxisEdge],
    orientation: StemOrientation,
    ppem: f64,
    profile: ScriptHintProfile,
) -> Vec<DetectedStem> {
    let n = edges.len();
    if n < 2 {
        return Vec::new();
    }

    // Maximum plausible ink stem thickness relative to ppem (prevents pairing outer left & right
    // sides of an entire wide box as one single thick stem when they are separate walls).
    let max_stem_px = if profile.is_cjk_family() {
        (ppem * 0.34).max(3.5)
    } else {
        (ppem * 0.42).max(4.0)
    };
    let min_stem_px = 0.05;

    // Score all candidate pairs `(i, j)` with `i < j`.
    let mut candidates: Vec<(f64, usize, usize, f64)> = Vec::new();
    for i in 0..n {
        for j in (i + 1)..n {
            let low = &edges[i];
            let high = &edges[j];
            let width = high.orig_pos - low.orig_pos;
            if width < min_stem_px || width > max_stem_px {
                continue;
            }
            if !pair_encloses_ink(low, high, orientation) {
                continue;
            }
            let overlap = low.minor_overlap(high);
            if overlap <= 0.05 {
                continue;
            }
            // Prefer narrow, strongly overlapping pairs (typical stems) over distant coincidental edges.
            let score = overlap / (width + 0.5);
            candidates.push((score, i, j, overlap));
        }
    }

    // Greedily pick best non-conflicting pairs (highest score first).
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut used = vec![false; n];
    let mut stems = Vec::new();

    for (_score, i, j, overlap) in candidates {
        if used[i] || used[j] {
            continue;
        }
        used[i] = true;
        used[j] = true;

        let low = &edges[i];
        let high = &edges[j];
        let orig_width = high.orig_pos - low.orig_pos;
        let is_serif = overlap < ppem * 0.14 && orig_width < ppem * 0.09;

        stems.push(DetectedStem {
            orientation,
            edge_a_idx: i,
            edge_b_idx: j,
            orig_edge_a: low.orig_pos,
            orig_edge_b: high.orig_pos,
            snapped_edge_a: low.snapped_pos,
            snapped_edge_b: high.snapped_pos,
            orig_width,
            snapped_width: orig_width,
            is_blue_aligned: low.blue_zone.is_some() || high.blue_zone.is_some(),
            is_serif,
            overlap_length: overlap,
            point_indices_a: low.points.clone(),
            point_indices_b: high.points.clone(),
        });
    }

    stems.sort_by(|a, b| a.orig_edge_a.total_cmp(&b.orig_edge_a));
    stems
}

// ============================================================================
// 7. Stem Snapping, Contrast Enforcement & CJK Stroke Regularization
// ============================================================================

struct SnapAxisParams {
    grid_step: f64,
    min_stem_width: f64,
    std_stem_width: f64,
    ppem: f64,
    slight_mode: bool,
    cjk_regularize: bool,
}

/// Compute effective minimum stem thickness respecting pixel grid quantum and small-ppem darkening.
fn effective_min_stem_width(
    configured_min_px: f64,
    grid_step: f64,
    ppem: f64,
    enable_darkening: bool,
) -> f64 {
    let base = configured_min_px.max(grid_step.max(1.0 / 3.0));
    if enable_darkening && ppem <= 14.0 && grid_step >= 0.99 {
        // Ensure thin strokes remain >= 1.0 full pixel at small sizes for crisp legibility.
        base.max(1.0)
    } else {
        base
    }
}

/// Quantize a stem width with optional standard-width regularization and strict minimum contrast floor.
fn quantize_stem_width(
    orig_width: f64,
    std_width: f64,
    grid_step: f64,
    min_stem_width: f64,
    ppem: f64,
) -> f64 {
    let step = grid_step.max(1e-3);
    // Subtle stem darkening at small ppem (<= 16px) prevents washed-out hairlines.
    let darkened = if ppem <= 16.0 {
        orig_width + 0.08 * (16.0 - ppem) / 16.0
    } else {
        orig_width
    };

    // Pull stems within 25% of the standard stem width toward the regularized standard width.
    let target = if (darkened - std_width).abs() <= std_width * 0.25 {
        0.5 * (darkened + std_width)
    } else {
        darkened
    };

    let snapped = quantize_to_grid(target, step);
    snapped.max(quantize_up_to_grid(min_stem_width, step))
}

/// Snap all detected stems and unlinked edges to the pixel/subpixel grid while enforcing
/// blue-zone anchoring, minimum stem contrast, CJK/Hangul equal spacing, and monotonic ordering.
fn snap_stems_and_edges(
    edges: &mut [AxisEdge],
    stems: &mut [DetectedStem],
    params: SnapAxisParams,
) {
    let step = if params.grid_step > 1e-6 {
        params.grid_step
    } else {
        1.0
    };

    // 1. Snap paired stems (blue-anchored edges take priority as anchor side).
    for stem in stems.iter_mut() {
        let a_idx = stem.edge_a_idx;
        let b_idx = stem.edge_b_idx;
        let a_blue = edges[a_idx].blue_zone.is_some();
        let b_blue = edges[b_idx].blue_zone.is_some();

        let target_w = if params.slight_mode {
            stem.orig_width.max(params.min_stem_width)
        } else {
            quantize_stem_width(
                stem.orig_width,
                params.std_stem_width,
                step,
                params.min_stem_width,
                params.ppem,
            )
        };

        let (new_a, new_b) = if a_blue && !b_blue {
            let a = edges[a_idx].snapped_pos;
            (a, a + target_w)
        } else if b_blue && !a_blue {
            let b = edges[b_idx].snapped_pos;
            (b - target_w, b)
        } else if a_blue && b_blue {
            let a = edges[a_idx].snapped_pos;
            let b = edges[b_idx].snapped_pos;
            if b - a >= params.min_stem_width {
                (a, b)
            } else {
                (a, a + quantize_up_to_grid(params.min_stem_width, step))
            }
        } else if params.slight_mode {
            // Slight mode: keep unlinked stems close to original position while enforcing contrast.
            let center = 0.5 * (stem.orig_edge_a + stem.orig_edge_b);
            let a = quantize_to_grid(center - 0.5 * target_w, step);
            (a, a + target_w)
        } else {
            // Snap the stem center or dominant edge to grid, preserving exact stem width `target_w`.
            let center = 0.5 * (stem.orig_edge_a + stem.orig_edge_b);
            let a_candidate = quantize_to_grid(center - 0.5 * target_w, step);
            let b_candidate = a_candidate + target_w;
            (a_candidate, b_candidate)
        };

        edges[a_idx].snapped_pos = new_a;
        edges[a_idx].is_snapped = true;
        edges[b_idx].snapped_pos = new_b;
        edges[b_idx].is_snapped = true;

        stem.snapped_edge_a = new_a;
        stem.snapped_edge_b = new_b;
        stem.snapped_width = new_b - new_a;
    }

    // 2. CJK/Hangul parallel stroke gap equalization for 3+ stacked stems (e.g., `三`, `한`, `글`, `목`).
    if params.cjk_regularize && stems.len() >= 3 {
        regularize_cjk_parallel_stems(edges, stems, step, params.min_stem_width);
    }

    // 3. Snap any remaining unpaired edges (preserving blue zones if already snapped).
    for edge in edges.iter_mut() {
        if !edge.is_snapped {
            edge.snapped_pos = quantize_to_grid(edge.orig_pos, step);
            edge.is_snapped = true;
        }
    }

    // 4. Enforce monotonic order among distinct non-overlapping stems so strokes never collide/invert.
    if stems.len() >= 2 {
        let min_gap = step;
        for idx in 1..stems.len() {
            let prev_top = stems[idx - 1].snapped_edge_b;
            let orig_gap = stems[idx].orig_edge_a - stems[idx - 1].orig_edge_b;
            // Only separate stems that were genuinely separated in the original outline.
            if orig_gap > 0.15 && stems[idx].snapped_edge_a < prev_top + min_gap {
                let shift = (prev_top + min_gap) - stems[idx].snapped_edge_a;
                let shift_q = quantize_up_to_grid(shift, step);
                stems[idx].snapped_edge_a += shift_q;
                stems[idx].snapped_edge_b += shift_q;
                let ea = stems[idx].edge_a_idx;
                let eb = stems[idx].edge_b_idx;
                edges[ea].snapped_pos = stems[idx].snapped_edge_a;
                edges[eb].snapped_pos = stems[idx].snapped_edge_b;
            }
        }
    }
}

/// Equalize spacing between interior parallel stems of a CJK/Hangul glyph bounded by
/// outer bottom/top (or left/right) stems so stroke rhythm stays visually balanced.
fn regularize_cjk_parallel_stems(
    edges: &mut [AxisEdge],
    stems: &mut [DetectedStem],
    grid_step: f64,
    min_stem_width: f64,
) {
    // Check that all stems are mutually disjoint in original coordinates (stacked strokes).
    for pair in stems.windows(2) {
        if pair[1].orig_edge_a <= pair[0].orig_edge_b + 0.05 {
            return;
        }
    }

    let first_orig = stems[0].orig_edge_a;
    let last_orig = stems[stems.len() - 1].orig_edge_b;
    let orig_span = last_orig - first_orig;
    if orig_span < 1.0 {
        return;
    }

    let first_snapped = stems[0].snapped_edge_a;
    let last_snapped = stems[stems.len() - 1].snapped_edge_b;
    let snapped_span = last_snapped - first_snapped;
    if snapped_span < (stems.len() as f64) * min_stem_width {
        return;
    }

    let last_idx = stems.len() - 1;
    for stem in &mut stems[1..last_idx] {
        if stem.is_blue_aligned {
            continue;
        }
        let orig_center = 0.5 * (stem.orig_edge_a + stem.orig_edge_b);
        let t = (orig_center - first_orig) / orig_span;
        let ideal_center = first_snapped + t * snapped_span;
        let w = stem.snapped_width.max(min_stem_width);
        let new_a = quantize_to_grid(ideal_center - 0.5 * w, grid_step);
        let new_b = new_a + w;
        stem.snapped_edge_a = new_a;
        stem.snapped_edge_b = new_b;
        edges[stem.edge_a_idx].snapped_pos = new_a;
        edges[stem.edge_b_idx].snapped_pos = new_b;
    }
}

// ============================================================================
// 8. Contour-Local IUP (Interpolate Untouched Points)
// ============================================================================

/// Apply snapped edge positions to contour points along either Y (`is_y = true`) or X (`is_y = false`),
/// then smoothly interpolate all untouched non-stem contour points via contour-local IUP.
fn apply_axis_edge_snaps_and_iup(
    original: &GlyphOutline,
    hinted: &mut GlyphOutline,
    edges: &[AxisEdge],
    is_y: bool,
) {
    let contour_count = original.contours.len().min(hinted.contours.len());
    let mut touched_per_contour: Vec<Vec<bool>> = original
        .contours
        .iter()
        .map(|c| vec![false; c.points.len()])
        .collect();

    // Anchor touched edge points to their snapped positions.
    for edge in edges {
        if !edge.is_snapped {
            continue;
        }
        let delta = edge.snapped_pos - edge.orig_pos;
        for &(ci, pi) in &edge.points {
            if ci < contour_count && pi < hinted.contours[ci].points.len() {
                if is_y {
                    hinted.contours[ci].points[pi].y = original.contours[ci].points[pi].y + delta;
                } else {
                    hinted.contours[ci].points[pi].x = original.contours[ci].points[pi].x + delta;
                }
                touched_per_contour[ci][pi] = true;
            }
        }
    }

    // Interpolate all untouched points contour-by-contour.
    #[allow(clippy::needless_range_loop)]
    for ci in 0..contour_count {
        let n = original.contours[ci].points.len();
        if n == 0 {
            continue;
        }
        let orig_vals: Vec<f64> = original.contours[ci]
            .points
            .iter()
            .map(|p| if is_y { p.y } else { p.x })
            .collect();
        let mut hinted_vals: Vec<f64> = hinted.contours[ci]
            .points
            .iter()
            .map(|p| if is_y { p.y } else { p.x })
            .collect();

        interpolate_untouched_points_1d(&orig_vals, &mut hinted_vals, &touched_per_contour[ci]);

        for (pt, val) in hinted.contours[ci].points.iter_mut().zip(hinted_vals) {
            if is_y {
                pt.y = val;
            } else {
                pt.x = val;
            }
        }
    }
}

/// TrueType-style 1D contour-local IUP (Interpolate Untouched Points).
///
/// Given a closed cyclic contour's original coordinates `orig`, current coordinates `hinted`
/// (with touched indices already updated), and boolean `touched` flags:
/// - **0 touched points**: leaves `hinted` untouched.
/// - **1 touched point**: shifts every untouched point by the same delta as that single point.
/// - **>= 2 touched points**: for every untouched point `p` lying cyclically between touched
///   neighbors `prev` and `next`:
///   - If `orig[p]` lies strictly between `orig[prev]` and `orig[next]`, linearly interpolates
///     its displacement proportionally.
///   - If `orig[p]` lies outside `[min(orig[prev], orig[next]), max(orig[prev], orig[next])]`,
///     clamps its displacement to the nearer bounding touched point (eliminating curve spikes).
pub fn interpolate_untouched_points_1d(orig: &[f64], hinted: &mut [f64], touched: &[bool]) {
    let n = orig.len().min(hinted.len()).min(touched.len());
    if n == 0 {
        return;
    }

    let touched_indices: Vec<usize> = (0..n).filter(|&i| touched[i]).collect();
    if touched_indices.is_empty() {
        return;
    }

    if touched_indices.len() == 1 {
        let t0 = touched_indices[0];
        let delta = hinted[t0] - orig[t0];
        for i in 0..n {
            if !touched[i] {
                hinted[i] = orig[i] + delta;
            }
        }
        return;
    }

    let k = touched_indices.len();
    for seg_i in 0..k {
        let t_prev = touched_indices[seg_i];
        let t_next = touched_indices[(seg_i + 1) % k];

        let o_prev = orig[t_prev];
        let o_next = orig[t_next];
        let d_prev = hinted[t_prev] - o_prev;
        let d_next = hinted[t_next] - o_next;

        let mut idx = (t_prev + 1) % n;
        while idx != t_next {
            if !touched[idx] {
                let o_p = orig[idx];
                let delta = if (o_next - o_prev).abs() <= 1e-12 {
                    if (d_next - d_prev).abs() <= 1e-12 {
                        d_prev
                    } else {
                        0.5 * (d_prev + d_next)
                    }
                } else if o_prev < o_next {
                    if o_p <= o_prev {
                        d_prev
                    } else if o_p >= o_next {
                        d_next
                    } else {
                        let t = (o_p - o_prev) / (o_next - o_prev);
                        d_prev + t * (d_next - d_prev)
                    }
                } else if o_p <= o_next {
                    d_next
                } else if o_p >= o_prev {
                    d_prev
                } else {
                    let t = (o_p - o_next) / (o_prev - o_next);
                    d_next + t * (d_prev - d_next)
                };
                hinted[idx] = o_p + delta;
            }
            idx = (idx + 1) % n;
        }
    }
}

// ============================================================================
// 9. Numeric Grid Helpers
// ============================================================================

#[inline]
fn quantize_to_grid(value: f64, step: f64) -> f64 {
    if step <= 1e-9 || !value.is_finite() {
        return value;
    }
    (value / step).round() * step
}

#[inline]
fn quantize_up_to_grid(value: f64, step: f64) -> f64 {
    if step <= 1e-9 || !value.is_finite() {
        return value;
    }
    (value / step).ceil() * step
}

fn median_slice(vals: &mut [f64]) -> f64 {
    vals.sort_by(f64::total_cmp);
    let mid = vals.len() / 2;
    if vals.len().is_multiple_of(2) && mid > 0 {
        0.5 * (vals[mid - 1] + vals[mid])
    } else {
        vals[mid]
    }
}

/// Helper to build a synthetic horizontal/vertical outline point helper (unused-free utility).
#[inline]
pub fn snapped_point_displacement(orig: Point2D, hinted: Point2D) -> f64 {
    orig.dist(hinted)
}

/// Measure the minimum horizontal or vertical stem thickness in a [`HintedOutline`].
pub fn min_hinted_stem_width(hinted: &HintedOutline, orientation: StemOrientation) -> Option<f64> {
    let list = match orientation {
        StemOrientation::Horizontal => &hinted.detected_h_stems,
        StemOrientation::Vertical => &hinted.detected_v_stems,
    };
    list.iter().map(|s| s.snapped_width).reduce(f64::min)
}

/// Compute mean absolute grid error (distance from nearest grid multiple) across all snapped stem edges.
pub fn stem_grid_alignment_error(hinted: &HintedOutline, orientation: StemOrientation) -> f64 {
    let (list, step) = match orientation {
        StemOrientation::Horizontal => (&hinted.detected_h_stems, hinted.mode.vertical_grid_step()),
        StemOrientation::Vertical => (&hinted.detected_v_stems, hinted.mode.horizontal_grid_step()),
    };
    if list.is_empty() || step <= 1e-9 {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut count = 0usize;
    for stem in list {
        sum += (stem.snapped_edge_a - quantize_to_grid(stem.snapped_edge_a, step)).abs();
        sum += (stem.snapped_edge_b - quantize_to_grid(stem.snapped_edge_b, step)).abs();
        count += 2;
    }
    sum / (count as f64)
}

/// Utility converting a hinted outline contour's points into raw `(x, y)` pairs for inspection.
pub fn contour_xy_pairs(contour: &OutlineContour) -> Vec<(f64, f64)> {
    contour
        .points
        .iter()
        .map(|p: &OutlinePoint| (p.x, p.y))
        .collect()
}
