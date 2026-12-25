//! Full Hancom Tab-Stop & Hanging-Indent Compatibility Engine (`tab_indent`).
//!
//! Implements version-faithful Hancom tab-stop resolution, leader glyph geometry,
//! hanging-indent / list-marker interaction, and HWP 5.0 vs HWPX 2× margin/indent
//! normalization verification:
//! - `AutoTabLeft` (hanging-indent automatic tab) and `AutoTabRight` (column right-edge tab).
//! - Custom `Left`, `Right`, `Center`, and `Decimal` tab stops with deterministic clamping.
//! - Leader glyph patterns (`Dot`, `CircleDot`, `Dash`, `LongDash`, `DashDot`, `DashDotDot`,
//!   `Solid` / underscore, `DoubleSlim`) with HWP 2010+ column phase-grid quantization vs
//!   HWP 97–2007 run-relative placement.
//! - Outdent / first-line-indent interaction with bullet & numbered list `NumberingLevel`
//!   hanging offsets (additive legacy vs HWP 2010+ override, plus HWP 97–2005 left clamping).
//! - HWP 5.0 vs HWPX 2× margin/indent scale verifier and document-wide auditor.

use crate::model::{
    BorderLineStyle, Document, DocumentFormat, HeadingKind, NumberingLevel, ParaShape, TabAlign,
    TabDef, TextOffsetType,
};
use crate::renderer::hancom_rules::compat_matrix::line_metrics::{round_div_i64, scale_permille};
use crate::renderer::hancom_rules::compat_matrix::{CompatProfile, QuirkFlags};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};

/// Provenance of a resolved tab stop candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TabSourceKind {
    /// Explicitly declared in `TabDef.stops`.
    ExplicitStop,
    /// Implicit stop injected by `TabDef.auto_tab_left` at hanging indent.
    AutoTabLeft,
    /// Implicit stop injected by `TabDef.auto_tab_right` at right margin edge.
    AutoTabRight,
    /// Fallback default grid stop (next multiple of 40pt = 4000 HWPUNIT).
    DefaultGrid,
    /// Implicit tab stop created by a bullet/numbered list hanging indent.
    ListHangingAutoTab,
}

/// Normalized tab stop entry in the effective sorted stop list for a paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveTabStop {
    pub position: HwpUnit,
    pub align: TabAlign,
    pub leader: BorderLineStyle,
    pub source: TabSourceKind,
}

/// Result of resolving the next tab stop from a horizontal cursor position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedTabTarget {
    pub start_x: HwpUnit,
    pub target_x: HwpUnit,
    pub advance: HwpUnit,
    pub align: TabAlign,
    pub leader: BorderLineStyle,
    pub source: TabSourceKind,
    pub wrapped_to_next_line: bool,
}

/// Visual & geometric recipe for a tab leader stroke or repeated glyph run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaderGlyphPattern {
    pub style: BorderLineStyle,
    /// Representative Unicode leader glyph (`'.'`, `'·'`, `'-'`, `'_'`, `'─'`, `'='`).
    pub glyph: char,
    /// Horizontal center-to-center pitch between repeated leader glyphs in HWPUNIT.
    pub pitch_hwp: HwpUnit,
    /// Nominal stroke thickness in HWPUNIT.
    pub stroke_width_hwp: HwpUnit,
    /// Vertical offset below baseline in HWPUNIT (0 = on baseline, negative = raised to midline).
    pub baseline_offset_hwp: HwpUnit,
    /// `true` for continuous vector rules (`Solid`, `DoubleSlim`, `LongDash` underscore);
    /// `false` for discrete repeated glyphs (`Dot`, `CircleDot`, `Dash`).
    pub is_continuous_rule: bool,
}

/// Exact horizontal placement of a tab leader span between `start_x` and `end_x`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaderPlacement {
    pub start_x: HwpUnit,
    pub end_x: HwpUnit,
    pub pattern: LeaderGlyphPattern,
    /// Exact deterministic X coordinates of every discrete leader glyph (or `[start, end]`
    /// endpoints for a continuous rule).
    pub glyph_positions_x: Vec<HwpUnit>,
    /// Whether glyph positions were snapped to the global column phase grid (HWP 2010+).
    pub phase_quantized: bool,
}

/// Resolved horizontal paragraph margin, first-line indent, hanging outdent, and list-marker
/// anchor coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HangingIndentGeometry {
    pub first_line_x: HwpUnit,
    pub continuation_line_x: HwpUnit,
    pub right_margin_x: HwpUnit,
    pub available_first_line_width: HwpUnit,
    pub available_continuation_width: HwpUnit,
    pub list_marker_x: Option<HwpUnit>,
    pub list_text_start_x: Option<HwpUnit>,
    pub implicit_auto_tab_left_x: Option<HwpUnit>,
    pub implicit_auto_tab_right_x: Option<HwpUnit>,
    pub clamped_outdent: bool,
}

/// Alignment result for the text segment immediately following a tab control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabSegmentAlignment {
    pub text_draw_x: HwpUnit,
    pub anchor_x: HwpUnit,
    pub segment_width: HwpUnit,
    pub decimal_anchor_offset: Option<HwpUnit>,
    pub leader: Option<LeaderPlacement>,
}

/// Diagnostic verification result for HWP 5.0 vs HWPX 2× margin/indent normalization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HwpxMarginScaleCheck {
    pub para_shape_id: u16,
    pub raw_margin_left: HwpUnit,
    pub raw_margin_right: HwpUnit,
    pub raw_indent: HwpUnit,
    pub normalized_margin_left: HwpUnit,
    pub normalized_margin_right: HwpUnit,
    pub normalized_indent: HwpUnit,
    pub suspected_double_scale: bool,
    /// Detected unit multiplier (`1` = canonical HWPUNIT, `2` = unnormalized HWPX 2× half-unit).
    pub scale_ratio_detected: i32,
    pub reason: String,
}

/// Resolve first-line, continuation-line, list-marker, and implicit auto-tab coordinates
/// for a paragraph according to Hancom version compatibility rules.
pub fn resolve_hanging_indent(
    para_shape: &ParaShape,
    content_width: HwpUnit,
    list_level: Option<&NumberingLevel>,
    base_font_size: HwpUnit,
    profile: &CompatProfile,
) -> HangingIndentGeometry {
    let quirks = profile.quirks;
    let cw = content_width.raw().max(1000);
    let em = base_font_size.raw().max(100);
    let margin_left = para_shape.margin_left.raw().max(0);
    let margin_right = para_shape.margin_right.raw().max(0);
    let right_margin_x = cw.saturating_sub(margin_right).max(margin_left + 100);
    let raw_indent = para_shape.indent.raw();

    let mut clamped_outdent = false;
    let mut list_marker_x = None;
    let mut list_text_start_x = None;
    let mut implicit_auto_tab_left_x = None;

    let (first_line_x, continuation_line_x) = if let Some(lvl) = list_level
        && !matches!(para_shape.heading_kind, HeadingKind::None)
    {
        let text_dist = match lvl.text_offset_type {
            TextOffsetType::Percent => round_div_i64(
                i64::from(em) * i64::from(lvl.text_distance.raw().max(0)),
                100,
            ),
            TextOffsetType::HwpUnit => lvl.text_distance.raw().max(0),
        };
        let marker_nominal = scale_permille(em, 1100);
        let marker_span = marker_nominal
            .saturating_add(lvl.width_adjust.raw())
            .saturating_add(text_dist)
            .max(scale_permille(em, 600));

        if lvl.auto_indent {
            if quirks.contains(QuirkFlags::LIST_HANGING_OVERRIDES_PARA_INDENT) {
                // HWP 2010+: list auto-indent anchors marker at margin_left and text at margin_left + marker_span
                let marker_x = margin_left;
                let text_x = margin_left.saturating_add(marker_span);
                list_marker_x = Some(HwpUnit::new(marker_x));
                list_text_start_x = Some(HwpUnit::new(text_x));
                implicit_auto_tab_left_x = Some(HwpUnit::new(text_x));
                (marker_x, text_x)
            } else {
                // HWP 97–2007: combines ParaShape.indent additively with list hanging width
                let raw_marker_x = margin_left.saturating_add(raw_indent);
                let marker_x = if raw_marker_x < 0
                    && quirks.contains(QuirkFlags::OUTDENT_CLAMPED_TO_LEFT_MARGIN)
                {
                    clamped_outdent = true;
                    0
                } else {
                    raw_marker_x
                };
                let text_x = marker_x.saturating_add(marker_span);
                list_marker_x = Some(HwpUnit::new(marker_x));
                list_text_start_x = Some(HwpUnit::new(text_x));
                implicit_auto_tab_left_x = Some(HwpUnit::new(text_x));
                (marker_x, text_x)
            }
        } else {
            let raw_first = margin_left.saturating_add(raw_indent);
            let first =
                if raw_first < 0 && quirks.contains(QuirkFlags::OUTDENT_CLAMPED_TO_LEFT_MARGIN) {
                    clamped_outdent = true;
                    0
                } else {
                    raw_first
                };
            list_marker_x = Some(HwpUnit::new(first));
            list_text_start_x = Some(HwpUnit::new(first.saturating_add(marker_span)));
            if raw_indent < 0 {
                implicit_auto_tab_left_x = Some(HwpUnit::new(margin_left));
            }
            (first, margin_left)
        }
    } else if raw_indent < 0 {
        // Non-list hanging indent (내어쓰기): first line shifts left by |indent|, continuation aligns to margin_left
        let raw_first = margin_left.saturating_add(raw_indent);
        let first = if raw_first < 0 && quirks.contains(QuirkFlags::OUTDENT_CLAMPED_TO_LEFT_MARGIN)
        {
            clamped_outdent = true;
            0
        } else {
            raw_first
        };
        implicit_auto_tab_left_x = Some(HwpUnit::new(margin_left));
        (first, margin_left)
    } else {
        // First-line indent (들여쓰기) or zero indent
        let first = margin_left.saturating_add(raw_indent);
        if margin_left > 0 {
            implicit_auto_tab_left_x = Some(HwpUnit::new(margin_left));
        }
        (first, margin_left)
    };

    let available_first_line_width = right_margin_x.saturating_sub(first_line_x).max(100);
    let available_continuation_width = right_margin_x.saturating_sub(continuation_line_x).max(100);

    HangingIndentGeometry {
        first_line_x: HwpUnit::new(first_line_x),
        continuation_line_x: HwpUnit::new(continuation_line_x),
        right_margin_x: HwpUnit::new(right_margin_x),
        available_first_line_width: HwpUnit::new(available_first_line_width),
        available_continuation_width: HwpUnit::new(available_continuation_width),
        list_marker_x,
        list_text_start_x,
        implicit_auto_tab_left_x,
        implicit_auto_tab_right_x: Some(HwpUnit::new(right_margin_x)),
        clamped_outdent,
    }
}

/// Build the merged, position-sorted list of effective tab stops combining explicit stops,
/// `AutoTabLeft`, `AutoTabRight`, and list hanging auto-tabs.
pub fn collect_effective_tab_stops(
    tab_def: &TabDef,
    hanging: &HangingIndentGeometry,
    profile: &CompatProfile,
) -> Vec<EffectiveTabStop> {
    let quirks = profile.quirks;
    let mut stops: Vec<EffectiveTabStop> = tab_def
        .stops
        .iter()
        .map(|s| EffectiveTabStop {
            position: s.position,
            align: s.align,
            leader: BorderLineStyle::from_legacy_kind(s.leader),
            source: TabSourceKind::ExplicitStop,
        })
        .collect();

    const COINCIDENT_EPS_HWP: i32 = 10;

    // AutoTabLeft / list hanging auto-tab
    if let Some(auto_left) = hanging.implicit_auto_tab_left_x {
        let is_list = hanging.list_text_start_x.is_some();
        let enabled = is_list
            || (tab_def.auto_tab_left
                && quirks.contains(QuirkFlags::AUTO_TAB_LEFT_AT_HANGING_INDENT));
        if enabled {
            let collides = stops
                .iter()
                .any(|s| (s.position.raw() - auto_left.raw()).abs() <= COINCIDENT_EPS_HWP);
            if !collides {
                stops.push(EffectiveTabStop {
                    position: auto_left,
                    align: TabAlign::Left,
                    leader: BorderLineStyle::None,
                    source: if is_list {
                        TabSourceKind::ListHangingAutoTab
                    } else {
                        TabSourceKind::AutoTabLeft
                    },
                });
            }
        }
    }

    // AutoTabRight at right margin edge
    if tab_def.auto_tab_right
        && quirks.contains(QuirkFlags::AUTO_TAB_RIGHT_AT_COLUMN_EDGE)
        && let Some(auto_right) = hanging.implicit_auto_tab_right_x
    {
        let collides = stops
            .iter()
            .any(|s| (s.position.raw() - auto_right.raw()).abs() <= COINCIDENT_EPS_HWP);
        if !collides {
            stops.push(EffectiveTabStop {
                position: auto_right,
                align: TabAlign::Right,
                leader: BorderLineStyle::None,
                source: TabSourceKind::AutoTabRight,
            });
        }
    }

    stops.sort_by_key(|s| (s.position.raw(), source_sort_rank(s.source)));
    stops
}

/// Resolve the next tab stop strictly ahead of `current_x`, falling back to the default
/// Hancom 40pt (4000 HWPUNIT) grid when no explicit or automatic stop remains.
pub fn resolve_next_tab_stop(
    current_x: HwpUnit,
    tab_def: &TabDef,
    hanging: &HangingIndentGeometry,
    default_tab_interval: HwpUnit,
    profile: &CompatProfile,
) -> ResolvedTabTarget {
    let quirks = profile.quirks;
    let stops = collect_effective_tab_stops(tab_def, hanging, profile);
    let cur = current_x.raw();
    let right_edge = hanging.right_margin_x.raw();

    let chosen = stops
        .iter()
        .copied()
        .find(|s| s.position.raw() > cur)
        .unwrap_or_else(|| {
            let step = if default_tab_interval.raw() > 0 {
                default_tab_interval.raw()
            } else if quirks.contains(QuirkFlags::LEGACY_TAB_DEFAULT_40PT) {
                4000
            } else {
                3600
            };
            let next_grid = (cur.div_euclid(step) + 1).saturating_mul(step);
            EffectiveTabStop {
                position: HwpUnit::new(next_grid),
                align: TabAlign::Left,
                leader: BorderLineStyle::None,
                source: TabSourceKind::DefaultGrid,
            }
        });

    if chosen.position.raw() > right_edge {
        if quirks.contains(QuirkFlags::TAB_PAST_RIGHT_MARGIN_WRAPS) {
            let wrapped_x = hanging.continuation_line_x.raw();
            return ResolvedTabTarget {
                start_x: current_x,
                target_x: HwpUnit::new(wrapped_x),
                advance: HwpUnit::ZERO,
                align: chosen.align,
                leader: chosen.leader,
                source: chosen.source,
                wrapped_to_next_line: true,
            };
        }
        let clamped_x = right_edge.max(cur);
        return ResolvedTabTarget {
            start_x: current_x,
            target_x: HwpUnit::new(clamped_x),
            advance: HwpUnit::new(clamped_x.saturating_sub(cur)),
            align: chosen.align,
            leader: chosen.leader,
            source: chosen.source,
            wrapped_to_next_line: false,
        };
    }

    ResolvedTabTarget {
        start_x: current_x,
        target_x: chosen.position,
        advance: HwpUnit::new(chosen.position.raw().saturating_sub(cur)),
        align: chosen.align,
        leader: chosen.leader,
        source: chosen.source,
        wrapped_to_next_line: false,
    }
}

/// Align the text segment following a resolved tab stop (`Left`, `Right`, `Center`, `Decimal`)
/// and compute any required leader glyph placement across the tab gap.
pub fn align_tab_segment(
    tab_target: &ResolvedTabTarget,
    segment_width: HwpUnit,
    text_before_decimal_width: Option<HwpUnit>,
    content_right_x: HwpUnit,
    base_font_size: HwpUnit,
    profile: &CompatProfile,
) -> TabSegmentAlignment {
    let start = tab_target.start_x.raw();
    let anchor = tab_target.target_x.raw();
    let seg_w = segment_width.raw().max(0);
    let right_limit = content_right_x.raw().max(anchor);

    let (raw_draw_x, decimal_offset) = match tab_target.align {
        TabAlign::Left => (anchor, None),
        TabAlign::Right => (anchor.saturating_sub(seg_w), None),
        TabAlign::Center => {
            let half_w = seg_w / 2;
            let centered = anchor.saturating_sub(half_w);
            let max_allowed = right_limit.saturating_sub(seg_w);
            (centered.min(max_allowed), None)
        }
        TabAlign::Decimal => {
            let before = text_before_decimal_width
                .map(HwpUnit::raw)
                .unwrap_or(seg_w)
                .clamp(0, seg_w);
            (anchor.saturating_sub(before), Some(HwpUnit::new(before)))
        }
    };

    // Never allow aligned text to collide backward into the pre-tab run unless wrapped
    let min_x = if tab_target.wrapped_to_next_line {
        0
    } else {
        start
    };
    let text_draw_x = raw_draw_x.max(min_x);

    let leader = if tab_target.wrapped_to_next_line {
        None
    } else {
        compute_leader_placement(
            tab_target.start_x,
            HwpUnit::new(text_draw_x),
            tab_target.leader,
            base_font_size,
            profile,
        )
    };

    TabSegmentAlignment {
        text_draw_x: HwpUnit::new(text_draw_x),
        anchor_x: tab_target.target_x,
        segment_width: HwpUnit::new(seg_w),
        decimal_anchor_offset: decimal_offset,
        leader,
    }
}

/// Compute exact deterministic leader glyph or rule positions spanning `[start_x, end_x]`.
///
/// - Respects Hancom's ~0.25em lead-in / lead-out breathing margins at both ends of the tab gap.
/// - When [`QuirkFlags::LEADER_GLYPH_CELL_QUANTIZED`] is set (HWP 2010+), discrete leader
///   dots/dashes snap to global multiples of `pitch_hwp` so multi-line TOC tables align
///   vertically down the page.
pub fn compute_leader_placement(
    start_x: HwpUnit,
    end_x: HwpUnit,
    style: BorderLineStyle,
    base_font_size: HwpUnit,
    profile: &CompatProfile,
) -> Option<LeaderPlacement> {
    if matches!(style, BorderLineStyle::None) {
        return None;
    }

    let em = base_font_size.raw().max(100);
    let pad = scale_permille(em, 250).max(150);
    let inner_start = start_x.raw().saturating_add(pad);
    let inner_end = end_x.raw().saturating_sub(pad);
    if inner_end <= inner_start {
        return None;
    }

    let pattern = leader_pattern_for_style(style, em);
    let quantized =
        !pattern.is_continuous_rule && profile.has_quirk(QuirkFlags::LEADER_GLYPH_CELL_QUANTIZED);

    let glyph_positions_x = if pattern.is_continuous_rule {
        vec![HwpUnit::new(inner_start), HwpUnit::new(inner_end)]
    } else {
        let pitch = pattern.pitch_hwp.raw().max(100);
        let first_x = if quantized {
            let rem = inner_start.rem_euclid(pitch);
            if rem == 0 {
                inner_start
            } else {
                inner_start.saturating_add(pitch - rem)
            }
        } else {
            inner_start
        };

        let mut positions = Vec::new();
        let mut x = first_x;
        while x <= inner_end {
            positions.push(HwpUnit::new(x));
            match x.checked_add(pitch) {
                Some(next) => x = next,
                None => break,
            }
        }
        positions
    };

    Some(LeaderPlacement {
        start_x: HwpUnit::new(inner_start),
        end_x: HwpUnit::new(inner_end),
        pattern,
        glyph_positions_x,
        phase_quantized: quantized,
    })
}

/// Locate the byte offset of the decimal alignment character inside a numeric/currency token.
///
/// Always prefers ASCII `.`; when [`QuirkFlags::DECIMAL_TAB_ALIGN_COMMA_AND_DOT`] is active
/// (HWP 2018+ / KS X 6101) and no `.` exists, falls back to `,` only if surrounded by digits
/// and followed by 1–2 trailing digits (European decimal comma, avoiding thousands separators).
pub fn find_decimal_split_index(text: &str, quirks: QuirkFlags) -> Option<usize> {
    if let Some(pos) = text.find('.') {
        return Some(pos);
    }
    if quirks.contains(QuirkFlags::DECIMAL_TAB_ALIGN_COMMA_AND_DOT)
        && let Some(pos) = text.rfind(',')
    {
        let before = &text[..pos];
        let after = &text[pos + 1..];
        let has_leading_digit = before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_digit());
        let trailing_digits = after.chars().take_while(|c| c.is_ascii_digit()).count();
        if has_leading_digit && (1..=2).contains(&trailing_digits) {
            return Some(pos);
        }
    }
    None
}

/// Verify whether a [`ParaShape`]'s margins and indent exhibit the HWPX 2× half-unit scaling
/// quirk (where OWPML `<hh:margin>` values are twice canonical HWP 5.0 HWPUNITs).
pub fn verify_hwp5_hwpx_margin_normalization(
    para_shape: &ParaShape,
    content_width: HwpUnit,
    format: DocumentFormat,
    profile: &CompatProfile,
) -> HwpxMarginScaleCheck {
    let raw_l = para_shape.margin_left.raw();
    let raw_r = para_shape.margin_right.raw();
    let raw_i = para_shape.indent.raw();
    let cw = content_width.raw().max(1000);

    let hwpx_context = matches!(format, DocumentFormat::Hwpx)
        || profile.has_quirk(QuirkFlags::HWPX_DOUBLE_MARGIN_UNITS);

    let provenance_char_flags = para_shape
        .unit_provenance
        .map(|p| p.left_is_char || p.right_is_char || p.indent_is_char)
        .unwrap_or(false);

    let combined_lr = raw_l.saturating_add(raw_r);
    let exceeds_content = combined_lr >= scale_permille(cw, 850);
    let huge_indent = raw_i.abs() > cw / 2;
    let all_even = (raw_l & 1) == 0 && (raw_r & 1) == 0 && (raw_i & 1) == 0;
    let any_nonzero = raw_l != 0 || raw_r != 0 || raw_i != 0;

    let (suspected, reason) = if !hwpx_context || !any_nonzero {
        (
            false,
            "Canonical 1x HWPUNIT margins (HWP5 or zero margins)".to_string(),
        )
    } else if exceeds_content || huge_indent {
        (
            true,
            format!(
                "HWPX margin/indent sum ({combined_lr} HWPUNIT, indent={raw_i}) exceeds single-scale envelope for content_width={cw}; likely unnormalized 2x HWPX values"
            ),
        )
    } else if provenance_char_flags && all_even && (raw_l >= 2000 || raw_i.abs() >= 2000) {
        (
            true,
            "HWPX CHAR-unit provenance with even >=2000 HWPUNIT values indicates unhalved 2x half-em scaling"
                .to_string(),
        )
    } else {
        (
            false,
            "HWPX margins already within canonical 1x HWPUNIT range".to_string(),
        )
    };

    if suspected {
        HwpxMarginScaleCheck {
            para_shape_id: para_shape.id,
            raw_margin_left: para_shape.margin_left,
            raw_margin_right: para_shape.margin_right,
            raw_indent: para_shape.indent,
            normalized_margin_left: HwpUnit::new(raw_l / 2),
            normalized_margin_right: HwpUnit::new(raw_r / 2),
            normalized_indent: HwpUnit::new(raw_i / 2),
            suspected_double_scale: true,
            scale_ratio_detected: 2,
            reason,
        }
    } else {
        HwpxMarginScaleCheck {
            para_shape_id: para_shape.id,
            raw_margin_left: para_shape.margin_left,
            raw_margin_right: para_shape.margin_right,
            raw_indent: para_shape.indent,
            normalized_margin_left: para_shape.margin_left,
            normalized_margin_right: para_shape.margin_right,
            normalized_indent: para_shape.indent,
            suspected_double_scale: false,
            scale_ratio_detected: 1,
            reason,
        }
    }
}

/// Audit every [`ParaShape`] in a [`Document`] for HWP5 vs HWPX 2× margin/indent anomalies.
pub fn audit_document_margin_scaling(
    doc: &Document,
    profile: &CompatProfile,
) -> Vec<HwpxMarginScaleCheck> {
    let content_width = doc
        .sections
        .first()
        .map(|s| s.page_def.content_width())
        .unwrap_or_else(|| HwpUnit::from_mm(150.0));

    doc.doc_info
        .para_shapes
        .iter()
        .map(|ps| verify_hwp5_hwpx_margin_normalization(ps, content_width, doc.format, profile))
        .collect()
}

// ── Internal helpers ─────────────────────────────────────────────────────────

const fn source_sort_rank(source: TabSourceKind) -> u8 {
    match source {
        TabSourceKind::ExplicitStop => 0,
        TabSourceKind::ListHangingAutoTab => 1,
        TabSourceKind::AutoTabLeft => 2,
        TabSourceKind::AutoTabRight => 3,
        TabSourceKind::DefaultGrid => 4,
    }
}

fn leader_pattern_for_style(style: BorderLineStyle, em_hwp: i32) -> LeaderGlyphPattern {
    let stroke_thin = scale_permille(em_hwp, 45).max(34);
    match style {
        BorderLineStyle::Dot => LeaderGlyphPattern {
            style,
            glyph: '.',
            pitch_hwp: scale_permille(em_hwp, 400).max(300).into_hwp(),
            stroke_width_hwp: HwpUnit::new(stroke_thin),
            baseline_offset_hwp: HwpUnit::ZERO,
            is_continuous_rule: false,
        },
        BorderLineStyle::CircleDot => LeaderGlyphPattern {
            style,
            glyph: '·',
            pitch_hwp: scale_permille(em_hwp, 450).max(350).into_hwp(),
            stroke_width_hwp: HwpUnit::new(stroke_thin),
            baseline_offset_hwp: HwpUnit::new(-scale_permille(em_hwp, 280)),
            is_continuous_rule: false,
        },
        BorderLineStyle::Dash | BorderLineStyle::DashDot | BorderLineStyle::DashDotDot => {
            LeaderGlyphPattern {
                style,
                glyph: '-',
                pitch_hwp: scale_permille(em_hwp, 550).max(400).into_hwp(),
                stroke_width_hwp: HwpUnit::new(stroke_thin),
                baseline_offset_hwp: HwpUnit::new(-scale_permille(em_hwp, 250)),
                is_continuous_rule: false,
            }
        }
        BorderLineStyle::LongDash => LeaderGlyphPattern {
            style,
            glyph: '─',
            pitch_hwp: scale_permille(em_hwp, 800).max(600).into_hwp(),
            stroke_width_hwp: HwpUnit::new(stroke_thin),
            baseline_offset_hwp: HwpUnit::new(-scale_permille(em_hwp, 250)),
            is_continuous_rule: false,
        },
        BorderLineStyle::DoubleSlim
        | BorderLineStyle::SlimThick
        | BorderLineStyle::ThickSlim
        | BorderLineStyle::SlimThickSlim => LeaderGlyphPattern {
            style,
            glyph: '=',
            pitch_hwp: HwpUnit::new(em_hwp),
            stroke_width_hwp: HwpUnit::new(stroke_thin.saturating_mul(2)),
            baseline_offset_hwp: HwpUnit::new(scale_permille(em_hwp, 100)),
            is_continuous_rule: true,
        },
        _ => LeaderGlyphPattern {
            style,
            glyph: '_',
            pitch_hwp: HwpUnit::new(em_hwp),
            stroke_width_hwp: HwpUnit::new(stroke_thin),
            baseline_offset_hwp: HwpUnit::new(scale_permille(em_hwp, 100)),
            is_continuous_rule: true,
        },
    }
}

trait IntoHwpUnitExt {
    fn into_hwp(self) -> HwpUnit;
}

impl IntoHwpUnitExt for i32 {
    #[inline]
    fn into_hwp(self) -> HwpUnit {
        HwpUnit::new(self)
    }
}
