//! Physics, tensor, derivation annotation, and chemical equilibrium layout engine.
//!
//! Provides exact mathematical typesetting for:
//! - Dirac bra-ket notation (`\bra`, `\ket`, `\braket`, `\mel`, `\ketbra`, `\ev`) with
//!   uniform auto-scaling `<`, `|`, `>` optical delimiters
//! - Multi-index covariant/contravariant staggered tensor scripts
//!   (`T^{\mu\nu}_{\phantom{\mu}\rho\sigma}`) with italic-correction optical kerning
//! - Feynman slash notation (`\slashed{p}`, `\slashed{\partial}`, `\slashed{D}`)
//! - Derivation annotations (`\boxed`, `\colorbox`, `\cancel`, `\bcancel`, `\xcancel`,
//!   `\cancelto`, `\overbrace`, `\underbrace`)
//! - Chemical reaction equilibrium arrows (`->`, `<-`, `⇌`, forward/backward biased,
//!   resonance `<->`, no-reaction `↛`) with auto-stretching shafts for above/below conditions
//!
//! Pure Rust (Edition 2024), zero `unsafe`, zero `std::time` (100% `wasm32`-safe).

use crate::paint::{
    BorderLineStyle, GroupMetadata, LayerNode, PaintColor, PaintCommand, SemanticRole, StrokeStyle,
    VectorPath,
};
use crate::renderer::equation::bridge::latex_to_ast;
use crate::renderer::equation::engine_pro::aligned_systems::take_braced_arg;
use crate::renderer::equation::engine_pro::{
    MathStyleContext, emit_delimiter_cmds, emit_layout_box_cmds, fill_path_cmd, fill_rect_cmd,
    layout_expr_box, make_rect, round_stroke, sanitize_dim, stroke_line_cmd, stroke_path_cmd,
    stroke_rect_cmd, translate_commands,
};
use crate::renderer::equation::symbols::parse_eq_color;
use crate::renderer::equation::visual_pro::{
    DelimiterKind, MathStyle, assemble_horizontal_brace, assemble_vertical_delimiter,
    italic_correction_em, optical_script_kern_em,
};
use crate::renderer::equation::{EqLayoutBox, EqNode, parse_equation};
use crate::units::RectPx;

// ---------------------------------------------------------------------------
// 1. Dirac Bra-Ket Notation
// ---------------------------------------------------------------------------

/// Dirac quantum mechanics bracket forms.
#[derive(Debug, Clone, PartialEq)]
pub enum DiracKind {
    /// `<psi|`
    Bra(EqNode),
    /// `|psi>`
    Ket(EqNode),
    /// `<phi|psi>`
    BraKet(EqNode, EqNode),
    /// Matrix element `<a|H|b>` (`\mel{a}{H}{b}`).
    MatrixElement(EqNode, EqNode, EqNode),
    /// Outer product `|psi><phi|` (`\ketbra{\psi}{\phi}`).
    OuterProduct(EqNode, EqNode),
    /// Expectation value `<A>`.
    ExpectationValue(EqNode),
}

/// Solved geometry and Paint IR v2 commands for a Dirac bra-ket expression.
#[derive(Debug, Clone)]
pub struct DiracLayout {
    /// Uniform auto-scaled vertical span of `<`, `|`, and `>` bars in pixels.
    pub bar_height_px: f64,
    pub left_delim_rect: Option<RectPx>,
    pub right_delim_rect: Option<RectPx>,
    pub inner_bar_rects: Vec<RectPx>,
    pub content_rects: Vec<RectPx>,
    pub width_px: f64,
    pub height_px: f64,
    pub baseline_px: f64,
    pub math_axis_y_px: f64,
    pub commands: Vec<PaintCommand>,
}

/// Lay out a Dirac bra-ket expression with uniform math-axis-centered auto-scaling bars.
pub fn layout_dirac(kind: &DiracKind, ctx: &MathStyleContext) -> DiracLayout {
    let em = ctx.effective_font_size_px();
    let axis_h = ctx.axis_height_px();
    let overhang = (em * 0.14).clamp(1.5, 4.0);
    let inner_pad = (em * 0.14).clamp(1.5, 4.0);

    // Collect ordered content boxes to compute a single symmetric delimiter height around math axis.
    let mut boxes: Vec<EqLayoutBox> = Vec::new();
    match kind {
        DiracKind::Bra(a) | DiracKind::Ket(a) | DiracKind::ExpectationValue(a) => {
            boxes.push(layout_expr_box(a, ctx));
        }
        DiracKind::BraKet(a, b) | DiracKind::OuterProduct(a, b) => {
            boxes.push(layout_expr_box(a, ctx));
            boxes.push(layout_expr_box(b, ctx));
        }
        DiracKind::MatrixElement(a, op, b) => {
            boxes.push(layout_expr_box(a, ctx));
            boxes.push(layout_expr_box(op, ctx));
            boxes.push(layout_expr_box(b, ctx));
        }
    }

    let mut max_above_axis = em * 0.65;
    let mut max_below_axis = em * 0.55;
    for bx in &boxes {
        let content_axis = (bx.baseline - axis_h).max(0.0);
        let below_axis = (bx.height - content_axis).max(0.0);
        max_above_axis = max_above_axis.max(content_axis);
        max_below_axis = max_below_axis.max(below_axis);
    }

    let half_span = max_above_axis.max(max_below_axis) + overhang;
    let bar_h = (2.0 * half_span).max(em * 1.15);
    let axis_y = half_span;
    let baseline_y = axis_y + axis_h;

    let mut commands = Vec::new();
    let left_delim_rect;
    let right_delim_rect;
    let mut inner_bar_rects = Vec::new();
    let mut content_rects = Vec::new();
    let mut cursor_x = 0.0_f64;

    let push_delim = |dk: DelimiterKind, x: f64, cmds: &mut Vec<PaintCommand>| -> RectPx {
        let asm = assemble_vertical_delimiter(dk, x, 0.0, bar_h, ctx.foreground_ref());
        cmds.extend(emit_delimiter_cmds(&asm));
        make_rect(x, 0.0, asm.width_px, asm.height_px)
    };

    let place_box = |bx: &EqLayoutBox, x: f64, cmds: &mut Vec<PaintCommand>| -> RectPx {
        let y = baseline_y - bx.baseline;
        cmds.extend(emit_layout_box_cmds(bx, x, y));
        make_rect(x, y, bx.width, bx.height)
    };

    match kind {
        DiracKind::Bra(_) => {
            let l = push_delim(DelimiterKind::LAngle, cursor_x, &mut commands);
            left_delim_rect = Some(l);
            cursor_x += l.width + inner_pad;

            let c = place_box(&boxes[0], cursor_x, &mut commands);
            cursor_x += c.width + inner_pad;
            content_rects.push(c);

            let r = push_delim(DelimiterKind::Vert, cursor_x, &mut commands);
            right_delim_rect = Some(r);
            cursor_x += r.width;
        }
        DiracKind::Ket(_) => {
            let l = push_delim(DelimiterKind::Vert, cursor_x, &mut commands);
            left_delim_rect = Some(l);
            cursor_x += l.width + inner_pad;

            let c = place_box(&boxes[0], cursor_x, &mut commands);
            cursor_x += c.width + inner_pad;
            content_rects.push(c);

            let r = push_delim(DelimiterKind::RAngle, cursor_x, &mut commands);
            right_delim_rect = Some(r);
            cursor_x += r.width;
        }
        DiracKind::ExpectationValue(_) => {
            let l = push_delim(DelimiterKind::LAngle, cursor_x, &mut commands);
            left_delim_rect = Some(l);
            cursor_x += l.width + inner_pad;

            let c = place_box(&boxes[0], cursor_x, &mut commands);
            cursor_x += c.width + inner_pad;
            content_rects.push(c);

            let r = push_delim(DelimiterKind::RAngle, cursor_x, &mut commands);
            right_delim_rect = Some(r);
            cursor_x += r.width;
        }
        DiracKind::BraKet(_, _) => {
            let l = push_delim(DelimiterKind::LAngle, cursor_x, &mut commands);
            left_delim_rect = Some(l);
            cursor_x += l.width + inner_pad;

            let c0 = place_box(&boxes[0], cursor_x, &mut commands);
            cursor_x += c0.width + inner_pad;
            content_rects.push(c0);

            let mid = push_delim(DelimiterKind::Vert, cursor_x, &mut commands);
            inner_bar_rects.push(mid);
            cursor_x += mid.width + inner_pad;

            let c1 = place_box(&boxes[1], cursor_x, &mut commands);
            cursor_x += c1.width + inner_pad;
            content_rects.push(c1);

            let r = push_delim(DelimiterKind::RAngle, cursor_x, &mut commands);
            right_delim_rect = Some(r);
            cursor_x += r.width;
        }
        DiracKind::MatrixElement(_, _, _) => {
            let l = push_delim(DelimiterKind::LAngle, cursor_x, &mut commands);
            left_delim_rect = Some(l);
            cursor_x += l.width + inner_pad;

            let c0 = place_box(&boxes[0], cursor_x, &mut commands);
            cursor_x += c0.width + inner_pad;
            content_rects.push(c0);

            let bar1 = push_delim(DelimiterKind::Vert, cursor_x, &mut commands);
            inner_bar_rects.push(bar1);
            cursor_x += bar1.width + inner_pad;

            let c1 = place_box(&boxes[1], cursor_x, &mut commands);
            cursor_x += c1.width + inner_pad;
            content_rects.push(c1);

            let bar2 = push_delim(DelimiterKind::Vert, cursor_x, &mut commands);
            inner_bar_rects.push(bar2);
            cursor_x += bar2.width + inner_pad;

            let c2 = place_box(&boxes[2], cursor_x, &mut commands);
            cursor_x += c2.width + inner_pad;
            content_rects.push(c2);

            let r = push_delim(DelimiterKind::RAngle, cursor_x, &mut commands);
            right_delim_rect = Some(r);
            cursor_x += r.width;
        }
        DiracKind::OuterProduct(_, _) => {
            let l = push_delim(DelimiterKind::Vert, cursor_x, &mut commands);
            left_delim_rect = Some(l);
            cursor_x += l.width + inner_pad;

            let c0 = place_box(&boxes[0], cursor_x, &mut commands);
            cursor_x += c0.width + inner_pad;
            content_rects.push(c0);

            let mid_r = push_delim(DelimiterKind::RAngle, cursor_x, &mut commands);
            inner_bar_rects.push(mid_r);
            cursor_x += mid_r.width + inner_pad * 0.5;

            let mid_l = push_delim(DelimiterKind::LAngle, cursor_x, &mut commands);
            inner_bar_rects.push(mid_l);
            cursor_x += mid_l.width + inner_pad;

            let c1 = place_box(&boxes[1], cursor_x, &mut commands);
            cursor_x += c1.width + inner_pad;
            content_rects.push(c1);

            let r = push_delim(DelimiterKind::Vert, cursor_x, &mut commands);
            right_delim_rect = Some(r);
            cursor_x += r.width;
        }
    }

    let actual_bar_h = left_delim_rect
        .map(|r| r.height)
        .or_else(|| right_delim_rect.map(|r| r.height))
        .unwrap_or(bar_h);

    DiracLayout {
        bar_height_px: actual_bar_h,
        left_delim_rect,
        right_delim_rect,
        inner_bar_rects,
        content_rects,
        width_px: cursor_x.max(em * 0.5),
        height_px: actual_bar_h.max(bar_h),
        baseline_px: baseline_y,
        math_axis_y_px: axis_y,
        commands,
    }
}

// ---------------------------------------------------------------------------
// 2. Multi-Index Staggered Covariant/Contravariant Tensors
// ---------------------------------------------------------------------------

/// Variance / vertical track of a tensor index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TensorIndexKind {
    /// Contravariant (upper / superscript) index.
    Upper,
    /// Covariant (lower / subscript) index.
    Lower,
}

/// One tensor index slot entry (visible or `\phantom` spacer).
#[derive(Debug, Clone, PartialEq)]
pub struct TensorIndex {
    pub kind: TensorIndexKind,
    pub node: EqNode,
    /// When `true`, advances the horizontal slot width without emitting visible ink (`\phantom`).
    pub phantom: bool,
}

impl TensorIndex {
    pub fn upper(node: EqNode) -> Self {
        Self {
            kind: TensorIndexKind::Upper,
            node,
            phantom: false,
        }
    }

    pub fn lower(node: EqNode) -> Self {
        Self {
            kind: TensorIndexKind::Lower,
            node,
            phantom: false,
        }
    }

    pub fn upper_script(script: &str) -> Self {
        Self::upper(parse_math_snippet(script))
    }

    pub fn lower_script(script: &str) -> Self {
        Self::lower(parse_math_snippet(script))
    }

    pub fn phantom_upper(node: EqNode) -> Self {
        Self {
            kind: TensorIndexKind::Upper,
            node,
            phantom: true,
        }
    }

    pub fn phantom_lower(node: EqNode) -> Self {
        Self {
            kind: TensorIndexKind::Lower,
            node,
            phantom: true,
        }
    }
}

/// Horizontal slot advancement strategy for multi-index tensors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TensorStaggerMode {
    /// Strict Einstein/GR ordering: each non-phantom index gets its own strictly advancing
    /// horizontal slot so upper/lower order is visually unambiguous (`T^{\mu\nu}{}_{\rho\sigma}`).
    #[default]
    Staggered,
    /// Independent upper and lower tracks where explicit `phantom` entries reserve horizontal
    /// clearance (matching `T^{\mu\nu}_{\phantom{\mu}\rho\sigma}` verbatim!).
    ExplicitSlots,
    /// Pairs consecutive opposite-variance indices vertically into shared slots (`T^{\mu}_{\nu}`).
    Compact,
}

/// Complete specification of a multi-index tensor expression.
#[derive(Debug, Clone, PartialEq)]
pub struct TensorSpec {
    pub base: EqNode,
    pub indices: Vec<TensorIndex>,
    pub stagger_mode: TensorStaggerMode,
    /// Fine inter-index kerning gap in pixels.
    pub index_gap_px: f64,
}

impl TensorSpec {
    pub fn new(base: EqNode, indices: Vec<TensorIndex>) -> Self {
        Self {
            base,
            indices,
            stagger_mode: TensorStaggerMode::Staggered,
            index_gap_px: 1.0,
        }
    }

    pub fn from_script(base_script: &str, indices: Vec<TensorIndex>) -> Self {
        Self::new(parse_math_snippet(base_script), indices)
    }

    pub fn with_mode(mut self, mode: TensorStaggerMode) -> Self {
        self.stagger_mode = mode;
        self
    }

    pub fn with_index_gap(mut self, gap_px: f64) -> Self {
        self.index_gap_px = sanitize_dim(gap_px);
        self
    }
}

/// Solved placement geometry of one tensor index.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TensorIndexPlacement {
    pub slot: usize,
    pub kind: TensorIndexKind,
    pub rect: RectPx,
    pub baseline_y_px: f64,
    pub is_phantom: bool,
}

/// Complete solved geometry and Paint IR v2 commands for a multi-index tensor.
#[derive(Debug, Clone)]
pub struct TensorLayout {
    pub base_rect: RectPx,
    pub placements: Vec<TensorIndexPlacement>,
    pub width_px: f64,
    pub height_px: f64,
    pub baseline_px: f64,
    pub commands: Vec<PaintCommand>,
}

/// Lay out a multi-index covariant/contravariant tensor with optical kerning and staggered slots.
pub fn layout_tensor(spec: &TensorSpec, ctx: &MathStyleContext) -> TensorLayout {
    let m = ctx.metrics();
    let sup_ctx = ctx.for_script();
    let sub_ctx = ctx.for_subscript();

    let base_bx = layout_expr_box(&spec.base, ctx);
    let base_char = trailing_symbol_char(&spec.base).unwrap_or('T');
    let ic_px = italic_correction_em(base_char, true) * m.em;
    let sup_kern = optical_script_kern_em(base_char, true, true) * m.em;
    let sub_kern = optical_script_kern_em(base_char, false, true) * m.em;

    let sup_shift = if ctx.math_style.is_cramped() {
        m.sup_shift_cramped
    } else if ctx.math_style.is_display() {
        m.sup_shift_display
    } else {
        m.sup_shift_normal
    };
    let sub_shift = m.sub_shift_alone.max(m.sub_shift_with_sup);

    // Measure every index box first.
    let measured: Vec<(&TensorIndex, EqLayoutBox)> = spec
        .indices
        .iter()
        .map(|idx| {
            let ic = match idx.kind {
                TensorIndexKind::Upper => &sup_ctx,
                TensorIndexKind::Lower => &sub_ctx,
            };
            (idx, layout_expr_box(&idx.node, ic))
        })
        .collect();

    // Resolve horizontal x-position and slot number for each index according to `stagger_mode`.
    let gap = sanitize_dim(spec.index_gap_px);
    let base_right = sanitize_dim(base_bx.width);
    let sup_start_x = (base_right + ic_px + sup_kern).max(base_right);
    let sub_start_x = (base_right + sub_kern).max(base_right * 0.82);

    let mut raw_x = Vec::with_capacity(measured.len());
    let mut slots = Vec::with_capacity(measured.len());

    match spec.stagger_mode {
        TensorStaggerMode::Staggered => {
            let mut cursor_x = sup_start_x.max(sub_start_x);
            for (slot, (idx, bx)) in measured.iter().enumerate() {
                let x = if slot == 0 {
                    match idx.kind {
                        TensorIndexKind::Upper => sup_start_x,
                        TensorIndexKind::Lower => sub_start_x,
                    }
                } else {
                    cursor_x
                };
                raw_x.push(x);
                slots.push(slot);
                cursor_x = x + sanitize_dim(bx.width) + gap;
            }
        }
        TensorStaggerMode::ExplicitSlots => {
            // Separate running cursors for Upper and Lower tracks so explicit `\phantom` entries
            // align covariant/contravariant indices exactly (e.g. `T^{\mu\nu}_{\phantom{\mu}\rho\sigma}`).
            let mut upper_x = sup_start_x;
            let mut lower_x = sub_start_x;
            let mut upper_slot = 0usize;
            let mut lower_slot = 0usize;
            for (idx, bx) in &measured {
                match idx.kind {
                    TensorIndexKind::Upper => {
                        raw_x.push(upper_x);
                        slots.push(upper_slot);
                        upper_x += sanitize_dim(bx.width) + gap;
                        upper_slot += 1;
                    }
                    TensorIndexKind::Lower => {
                        raw_x.push(lower_x);
                        slots.push(lower_slot);
                        lower_x += sanitize_dim(bx.width) + gap;
                        lower_slot += 1;
                    }
                }
            }
        }
        TensorStaggerMode::Compact => {
            let mut slot_x = sup_start_x.max(sub_start_x);
            let mut slot_idx = 0usize;
            let mut i = 0usize;
            while i < measured.len() {
                let (idx_a, bx_a) = &measured[i];
                if i + 1 < measured.len() && measured[i + 1].0.kind != idx_a.kind {
                    let (idx_b, bx_b) = &measured[i + 1];
                    let xa = if slot_idx == 0 && idx_a.kind == TensorIndexKind::Lower {
                        sub_start_x
                    } else {
                        slot_x
                    };
                    let xb = if slot_idx == 0 && idx_b.kind == TensorIndexKind::Lower {
                        sub_start_x
                    } else {
                        slot_x
                    };
                    raw_x.push(xa);
                    slots.push(slot_idx);
                    raw_x.push(xb);
                    slots.push(slot_idx);
                    let w = sanitize_dim(bx_a.width).max(sanitize_dim(bx_b.width));
                    slot_x = xa.max(xb) + w + gap;
                    slot_idx += 1;
                    i += 2;
                } else {
                    let x = if slot_idx == 0 && idx_a.kind == TensorIndexKind::Lower {
                        sub_start_x
                    } else {
                        slot_x
                    };
                    raw_x.push(x);
                    slots.push(slot_idx);
                    slot_x = x + sanitize_dim(bx_a.width) + gap;
                    slot_idx += 1;
                    i += 1;
                }
            }
        }
    }

    // Compute vertical bounds relative to base baseline (`y = 0` = base baseline).
    let mut max_ascent = base_bx.baseline.max(0.0);
    let mut max_descent = (base_bx.height - base_bx.baseline).max(0.0);

    for (idx, bx) in &measured {
        let asc = bx.baseline.max(0.0);
        let desc = (bx.height - bx.baseline).max(0.0);
        match idx.kind {
            TensorIndexKind::Upper => {
                max_ascent = max_ascent.max(sup_shift + asc);
                max_descent = max_descent.max(desc - sup_shift);
            }
            TensorIndexKind::Lower => {
                max_ascent = max_ascent.max(asc - sub_shift);
                max_descent = max_descent.max(sub_shift + desc);
            }
        }
    }

    let baseline_y = max_ascent;
    let total_h = (max_ascent + max_descent).max(base_bx.height);
    let mut commands = Vec::new();

    // Emit base symbol.
    let base_y = baseline_y - base_bx.baseline;
    commands.extend(emit_layout_box_cmds(&base_bx, 0.0, base_y));
    let base_rect = make_rect(0.0, base_y, base_bx.width, base_bx.height);

    // Emit all non-phantom indices and record exact placements.
    let mut placements = Vec::with_capacity(measured.len());
    let mut total_w = base_right;

    for (((idx, bx), x), slot) in measured.into_iter().zip(raw_x).zip(slots) {
        let idx_baseline = match idx.kind {
            TensorIndexKind::Upper => baseline_y - sup_shift,
            TensorIndexKind::Lower => baseline_y + sub_shift,
        };
        let idx_y = idx_baseline - bx.baseline;
        if !idx.phantom {
            commands.extend(emit_layout_box_cmds(&bx, x, idx_y));
        }
        let rect = make_rect(x, idx_y, bx.width, bx.height);
        total_w = total_w.max(rect.x + rect.width);
        placements.push(TensorIndexPlacement {
            slot,
            kind: idx.kind,
            rect,
            baseline_y_px: idx_baseline,
            is_phantom: idx.phantom,
        });
    }

    TensorLayout {
        base_rect,
        placements,
        width_px: total_w,
        height_px: total_h,
        baseline_px: baseline_y,
        commands,
    }
}

// ---------------------------------------------------------------------------
// 3. Feynman Slash Notation
// ---------------------------------------------------------------------------

/// Specification for Feynman slash notation (`\slashed{p}`, `\slashed{\partial}`, `\slashed{D}`).
#[derive(Debug, Clone, PartialEq)]
pub struct FeynmanSlashSpec {
    pub body: EqNode,
    /// Forward slant angle of the slash in degrees from horizontal (default `64.0`).
    pub slant_deg: f64,
    /// Vertical overhang above and below the body box in pixels.
    pub overhang_px: f64,
    /// Optional explicit slash stroke thickness (`None` uses optical rule thickness).
    pub stroke_width_px: Option<f64>,
    pub color: Option<PaintColor>,
    /// Emit a subtle background-colored halo under the slash for crisp separation over bold glyphs.
    pub halo: bool,
}

impl FeynmanSlashSpec {
    pub fn new(body: EqNode) -> Self {
        Self {
            body,
            slant_deg: 64.0,
            overhang_px: 2.0,
            stroke_width_px: None,
            color: None,
            halo: true,
        }
    }

    pub fn from_script(script: &str) -> Self {
        Self::new(parse_math_snippet(script))
    }
}

/// Solved geometry and Paint IR v2 commands for a Feynman-slashed symbol.
#[derive(Debug, Clone)]
pub struct FeynmanSlashLayout {
    pub body_rect: RectPx,
    pub slash_start: (f64, f64),
    pub slash_end: (f64, f64),
    pub width_px: f64,
    pub height_px: f64,
    pub baseline_px: f64,
    pub commands: Vec<PaintCommand>,
}

/// Lay out a Feynman-slashed expression with a forward diagonal stroke through its optical center.
pub fn layout_feynman_slash(spec: &FeynmanSlashSpec, ctx: &MathStyleContext) -> FeynmanSlashLayout {
    let body_bx = layout_expr_box(&spec.body, ctx);
    let overhang = sanitize_dim(spec.overhang_px);
    let slant_rad = spec.slant_deg.clamp(35.0, 82.0).to_radians();
    let sw = spec
        .stroke_width_px
        .map(sanitize_dim)
        .filter(|&w| w > 0.0)
        .unwrap_or_else(|| (ctx.rule_thickness_px() * 1.15).clamp(0.9, 2.2));
    let color = spec.color.unwrap_or(ctx.foreground);

    let half_h = (body_bx.height * 0.5 + overhang).max(4.0);
    let half_dx = half_h / slant_rad.tan();
    let extra_x = (half_dx - body_bx.width * 0.45).max(0.0);

    let body_x = extra_x;
    let body_y = overhang;
    let body_rect = make_rect(body_x, body_y, body_bx.width, body_bx.height);
    let center_x = body_rect.x + body_rect.width * 0.5;
    let center_y = body_rect.y + body_rect.height * 0.5;

    // Forward slash: bottom-left -> top-right (`y` decreases upward in screen coords).
    let slash_start = (center_x - half_dx, center_y + half_h);
    let slash_end = (center_x + half_dx, center_y - half_h);

    let mut commands = emit_layout_box_cmds(&body_bx, body_x, body_y);
    if spec.halo {
        commands.push(stroke_line_cmd(
            slash_start.0,
            slash_start.1,
            slash_end.0,
            slash_end.1,
            round_stroke(sw + 1.8),
            ctx.whiteout_color,
            BorderLineStyle::Solid,
        ));
    }
    commands.push(stroke_line_cmd(
        slash_start.0,
        slash_start.1,
        slash_end.0,
        slash_end.1,
        round_stroke(sw),
        color,
        BorderLineStyle::Solid,
    ));

    let width_px = (body_rect.x + body_rect.width + extra_x).max(slash_end.0 + sw);
    let height_px = body_bx.height + 2.0 * overhang;

    FeynmanSlashLayout {
        body_rect,
        slash_start,
        slash_end,
        width_px,
        height_px,
        baseline_px: body_y + body_bx.baseline,
        commands,
    }
}

// ---------------------------------------------------------------------------
// 4. Derivation Annotations (`\boxed`, `\colorbox`, `\cancel`, `\bcancel`, `\xcancel`, `\cancelto`)
// ---------------------------------------------------------------------------

/// Visual derivation annotation applied around or over an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum DerivationAnnotationKind {
    /// Framed result box (`\boxed{...}` / `\fbox{...}`).
    Boxed {
        border_color: Option<PaintColor>,
        fill_color: Option<PaintColor>,
        padding_px: f64,
        corner_radius_px: f64,
        stroke_width_px: f64,
    },
    /// Colored foreground and/or shaded highlight backdrop (`\color` / `\colorbox`).
    Colored {
        fg_color: PaintColor,
        bg_color: Option<PaintColor>,
        padding_px: f64,
    },
    /// Forward cancellation diagonal (bottom-left to top-right) with optional `\cancelto{v}{x}` target.
    Cancel {
        stroke_color: Option<PaintColor>,
        stroke_width_px: f64,
        to_value: Option<Box<EqNode>>,
    },
    /// Backward cancellation diagonal (top-left to bottom-right, `\bcancel`).
    BCancel {
        stroke_color: Option<PaintColor>,
        stroke_width_px: f64,
    },
    /// Dual-diagonal cross cancellation (`\xcancel`).
    XCancel {
        stroke_color: Option<PaintColor>,
        stroke_width_px: f64,
    },
    /// Stretchable curly overbrace with derivation callout label above.
    OverBrace { label: Box<EqNode> },
    /// Stretchable curly underbrace with derivation callout label below.
    UnderBrace { label: Box<EqNode> },
}

/// Complete specification of an annotated derivation expression.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotatedExprSpec {
    pub body: EqNode,
    pub annotation: DerivationAnnotationKind,
}

impl AnnotatedExprSpec {
    pub fn boxed(body: EqNode) -> Self {
        Self {
            body,
            annotation: DerivationAnnotationKind::Boxed {
                border_color: None,
                fill_color: None,
                padding_px: 4.5,
                corner_radius_px: 0.0,
                stroke_width_px: 1.0,
            },
        }
    }

    pub fn cancel(body: EqNode, to_value: Option<EqNode>) -> Self {
        Self {
            body,
            annotation: DerivationAnnotationKind::Cancel {
                stroke_color: None,
                stroke_width_px: 1.1,
                to_value: to_value.map(Box::new),
            },
        }
    }

    pub fn bcancel(body: EqNode) -> Self {
        Self {
            body,
            annotation: DerivationAnnotationKind::BCancel {
                stroke_color: None,
                stroke_width_px: 1.1,
            },
        }
    }

    pub fn xcancel(body: EqNode) -> Self {
        Self {
            body,
            annotation: DerivationAnnotationKind::XCancel {
                stroke_color: None,
                stroke_width_px: 1.1,
            },
        }
    }
}

/// Solved geometry and Paint IR v2 commands for an annotated derivation expression.
#[derive(Debug, Clone)]
pub struct AnnotatedExprLayout {
    pub body_rect: RectPx,
    pub frame_rect: RectPx,
    /// Exact line segments `((x1, y1), (x2, y2))` emitted for cancel/bcancel/xcancel annotations.
    pub cancel_segments: Vec<((f64, f64), (f64, f64))>,
    pub to_value_rect: Option<RectPx>,
    pub width_px: f64,
    pub height_px: f64,
    pub baseline_px: f64,
    pub commands: Vec<PaintCommand>,
}

/// Lay out a boxed, colored, cancelled, or braced derivation annotation.
pub fn layout_annotated_expr(
    spec: &AnnotatedExprSpec,
    ctx: &MathStyleContext,
) -> AnnotatedExprLayout {
    let mut commands = Vec::new();
    let mut cancel_segments = Vec::new();
    let mut to_value_rect = None;

    match &spec.annotation {
        DerivationAnnotationKind::Boxed {
            border_color,
            fill_color,
            padding_px,
            corner_radius_px,
            stroke_width_px,
        } => {
            let body_bx = layout_expr_box(&spec.body, ctx);
            let pad = sanitize_dim(*padding_px).max(2.0);
            let sw = sanitize_dim(*stroke_width_px).max(ctx.rule_thickness_px());
            let frame_w = body_bx.width + 2.0 * pad + sw;
            let frame_h = body_bx.height + 2.0 * pad + sw;
            let frame_rect = make_rect(sw * 0.5, sw * 0.5, frame_w - sw, frame_h - sw);
            let body_x = pad + sw * 0.5;
            let body_y = pad + sw * 0.5;
            let body_rect = make_rect(body_x, body_y, body_bx.width, body_bx.height);
            let border = border_color.unwrap_or(ctx.foreground);

            if let Some(fill) = fill_color {
                if *corner_radius_px > 0.5 {
                    let r = sanitize_dim(*corner_radius_px);
                    let path = VectorPath::from_rounded_rect(
                        frame_rect.x,
                        frame_rect.y,
                        frame_rect.width,
                        frame_rect.height,
                        r,
                        r,
                    );
                    commands.push(fill_path_cmd(path, *fill));
                } else {
                    commands.push(fill_rect_cmd(frame_rect, *fill));
                }
            }

            commands.extend(emit_layout_box_cmds(&body_bx, body_x, body_y));

            if *corner_radius_px > 0.5 {
                let r = sanitize_dim(*corner_radius_px);
                let path = VectorPath::from_rounded_rect(
                    frame_rect.x,
                    frame_rect.y,
                    frame_rect.width,
                    frame_rect.height,
                    r,
                    r,
                );
                commands.push(stroke_path_cmd(path, StrokeStyle::solid(sw), border));
            } else {
                commands.push(stroke_rect_cmd(frame_rect, StrokeStyle::solid(sw), border));
            }

            AnnotatedExprLayout {
                body_rect,
                frame_rect,
                cancel_segments,
                to_value_rect,
                width_px: frame_w,
                height_px: frame_h,
                baseline_px: body_y + body_bx.baseline,
                commands,
            }
        }
        DerivationAnnotationKind::Colored {
            fg_color,
            bg_color,
            padding_px,
        } => {
            let fg_ctx = ctx.with_foreground(*fg_color);
            let body_bx = layout_expr_box(&spec.body, &fg_ctx);
            let pad = if bg_color.is_some() {
                sanitize_dim(*padding_px).max(2.0)
            } else {
                0.0
            };
            let frame_rect = make_rect(
                0.0,
                0.0,
                body_bx.width + 2.0 * pad,
                body_bx.height + 2.0 * pad,
            );
            let body_rect = make_rect(pad, pad, body_bx.width, body_bx.height);
            if let Some(bg) = bg_color {
                commands.push(fill_rect_cmd(frame_rect, *bg));
            }
            commands.extend(emit_layout_box_cmds(&body_bx, pad, pad));
            AnnotatedExprLayout {
                body_rect,
                frame_rect,
                cancel_segments,
                to_value_rect,
                width_px: frame_rect.width,
                height_px: frame_rect.height,
                baseline_px: pad + body_bx.baseline,
                commands,
            }
        }
        DerivationAnnotationKind::Cancel {
            stroke_color,
            stroke_width_px,
            to_value,
        } => {
            let body_bx = layout_expr_box(&spec.body, ctx);
            let sw = sanitize_dim(*stroke_width_px).max(ctx.rule_thickness_px());
            let color = stroke_color.unwrap_or(ctx.foreground);
            let pad_x = 2.0;
            let mut pad_top: f64 = 2.0;
            let pad_bot = 2.0;

            let val_bx = to_value
                .as_deref()
                .map(|v| layout_expr_box(v, &ctx.for_script().with_foreground(color)));
            if let Some(vb) = &val_bx {
                pad_top = pad_top.max(vb.height * 0.85 + 2.0);
            }

            let body_x = pad_x;
            let body_y = pad_top;
            let body_rect = make_rect(body_x, body_y, body_bx.width, body_bx.height);
            commands.extend(emit_layout_box_cmds(&body_bx, body_x, body_y));

            let p0 = (body_rect.x - 1.5, body_rect.y + body_rect.height + 1.5);
            let p1 = (body_rect.x + body_rect.width + 2.0, body_rect.y - 1.5);
            commands.push(stroke_line_cmd(
                p0.0,
                p0.1,
                p1.0,
                p1.1,
                round_stroke(sw),
                color,
                BorderLineStyle::Solid,
            ));
            cancel_segments.push((p0, p1));

            let mut total_w = body_rect.x + body_rect.width + pad_x + 2.0;
            let total_h = body_rect.y + body_rect.height + pad_bot + 2.0;

            if let Some(vb) = val_bx {
                // Draw small arrowhead at `p1` and place target value neatly at top-right.
                let dx = p1.0 - p0.0;
                let dy = p1.1 - p0.1;
                let len = dx.hypot(dy).max(1e-6);
                let (ux, uy) = (dx / len, dy / len);
                let head_len = (ctx.effective_font_size_px() * 0.26).clamp(3.5, 6.5);
                let head_hw = head_len * 0.45;
                let (nx, ny) = (uy, -ux);
                let w1 = (
                    p1.0 - ux * head_len + nx * head_hw,
                    p1.1 - uy * head_len + ny * head_hw,
                );
                let w2 = (
                    p1.0 - ux * head_len - nx * head_hw,
                    p1.1 - uy * head_len - ny * head_hw,
                );
                let mut arrow = VectorPath::new();
                arrow
                    .move_to(p1.0, p1.1)
                    .line_to(w1.0, w1.1)
                    .line_to(w2.0, w2.1)
                    .close();
                commands.push(fill_path_cmd(arrow, color));

                let vx = p1.0 + 2.0;
                let vy = (p1.1 - vb.height * 0.7).max(0.0);
                commands.extend(emit_layout_box_cmds(&vb, vx, vy));
                let vr = make_rect(vx, vy, vb.width, vb.height);
                total_w = total_w.max(vr.x + vr.width);
                to_value_rect = Some(vr);
            }

            let frame_rect = make_rect(0.0, 0.0, total_w, total_h);
            AnnotatedExprLayout {
                body_rect,
                frame_rect,
                cancel_segments,
                to_value_rect,
                width_px: total_w,
                height_px: total_h,
                baseline_px: body_y + body_bx.baseline,
                commands,
            }
        }
        DerivationAnnotationKind::BCancel {
            stroke_color,
            stroke_width_px,
        } => {
            let body_bx = layout_expr_box(&spec.body, ctx);
            let sw = sanitize_dim(*stroke_width_px).max(ctx.rule_thickness_px());
            let color = stroke_color.unwrap_or(ctx.foreground);
            let pad = 2.0;
            let body_rect = make_rect(pad, pad, body_bx.width, body_bx.height);
            commands.extend(emit_layout_box_cmds(&body_bx, pad, pad));

            let p0 = (body_rect.x - 1.5, body_rect.y - 1.5);
            let p1 = (
                body_rect.x + body_rect.width + 1.5,
                body_rect.y + body_rect.height + 1.5,
            );
            commands.push(stroke_line_cmd(
                p0.0,
                p0.1,
                p1.0,
                p1.1,
                round_stroke(sw),
                color,
                BorderLineStyle::Solid,
            ));
            cancel_segments.push((p0, p1));

            let frame_rect = make_rect(
                0.0,
                0.0,
                body_bx.width + 2.0 * pad,
                body_bx.height + 2.0 * pad,
            );
            AnnotatedExprLayout {
                body_rect,
                frame_rect,
                cancel_segments,
                to_value_rect,
                width_px: frame_rect.width,
                height_px: frame_rect.height,
                baseline_px: pad + body_bx.baseline,
                commands,
            }
        }
        DerivationAnnotationKind::XCancel {
            stroke_color,
            stroke_width_px,
        } => {
            let body_bx = layout_expr_box(&spec.body, ctx);
            let sw = sanitize_dim(*stroke_width_px).max(ctx.rule_thickness_px());
            let color = stroke_color.unwrap_or(ctx.foreground);
            let pad = 2.0;
            let body_rect = make_rect(pad, pad, body_bx.width, body_bx.height);
            commands.extend(emit_layout_box_cmds(&body_bx, pad, pad));

            let fwd0 = (body_rect.x - 1.5, body_rect.y + body_rect.height + 1.5);
            let fwd1 = (body_rect.x + body_rect.width + 1.5, body_rect.y - 1.5);
            let bwd0 = (body_rect.x - 1.5, body_rect.y - 1.5);
            let bwd1 = (
                body_rect.x + body_rect.width + 1.5,
                body_rect.y + body_rect.height + 1.5,
            );
            commands.push(stroke_line_cmd(
                fwd0.0,
                fwd0.1,
                fwd1.0,
                fwd1.1,
                round_stroke(sw),
                color,
                BorderLineStyle::Solid,
            ));
            commands.push(stroke_line_cmd(
                bwd0.0,
                bwd0.1,
                bwd1.0,
                bwd1.1,
                round_stroke(sw),
                color,
                BorderLineStyle::Solid,
            ));
            cancel_segments.push((fwd0, fwd1));
            cancel_segments.push((bwd0, bwd1));

            let frame_rect = make_rect(
                0.0,
                0.0,
                body_bx.width + 2.0 * pad,
                body_bx.height + 2.0 * pad,
            );
            AnnotatedExprLayout {
                body_rect,
                frame_rect,
                cancel_segments,
                to_value_rect,
                width_px: frame_rect.width,
                height_px: frame_rect.height,
                baseline_px: pad + body_bx.baseline,
                commands,
            }
        }
        DerivationAnnotationKind::OverBrace { label }
        | DerivationAnnotationKind::UnderBrace { label } => {
            let is_over = matches!(spec.annotation, DerivationAnnotationKind::OverBrace { .. });
            let body_bx = layout_expr_box(&spec.body, ctx);
            let lbl_bx = layout_expr_box(label, &ctx.for_script());
            let brace_w = body_bx.width.max(12.0);
            let total_w = brace_w.max(lbl_bx.width);
            let gap = 2.5;

            let body_x = (total_w - body_bx.width) * 0.5;
            let brace_x = (total_w - brace_w) * 0.5;
            let lbl_x = (total_w - lbl_bx.width) * 0.5;

            let sample_brace =
                assemble_horizontal_brace(is_over, 0.0, 0.0, brace_w, ctx.foreground_ref());
            let brace_h = sample_brace.height_px;

            let (body_y, brace_y, lbl_y, total_h) = if is_over {
                let ly = 0.0;
                let by_brace = lbl_bx.height + gap;
                let by_body = by_brace + brace_h + gap;
                (by_body, by_brace, ly, by_body + body_bx.height)
            } else {
                let by_body = 0.0;
                let by_brace = body_bx.height + gap;
                let ly = by_brace + brace_h + gap;
                (by_body, by_brace, ly, ly + lbl_bx.height)
            };

            let brace_asm =
                assemble_horizontal_brace(is_over, brace_x, brace_y, brace_w, ctx.foreground_ref());
            commands.extend(emit_layout_box_cmds(&body_bx, body_x, body_y));
            commands.extend(emit_delimiter_cmds(&brace_asm));
            commands.extend(emit_layout_box_cmds(&lbl_bx, lbl_x, lbl_y));

            let body_rect = make_rect(body_x, body_y, body_bx.width, body_bx.height);
            let frame_rect = make_rect(0.0, 0.0, total_w, total_h);
            AnnotatedExprLayout {
                body_rect,
                frame_rect,
                cancel_segments,
                to_value_rect: Some(make_rect(lbl_x, lbl_y, lbl_bx.width, lbl_bx.height)),
                width_px: total_w,
                height_px: total_h,
                baseline_px: body_y + body_bx.baseline,
                commands,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Chemical Reaction Equilibrium Arrows with Above/Below Conditions
// ---------------------------------------------------------------------------

/// Reaction arrow style for chemical equations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EquilibriumArrowKind {
    /// Irreversible forward reaction (`->`).
    Forward,
    /// Reverse reaction (`<-`).
    Backward,
    /// Dynamic equilibrium dual half-harpoons (`⇌`).
    #[default]
    Equilibrium,
    /// Forward-favored equilibrium (long upper right-harpoon, shorter lower left-harpoon).
    EquilibriumForwardBiased,
    /// Backward-favored equilibrium (shorter upper right-harpoon, long lower left-harpoon).
    EquilibriumBackwardBiased,
    /// Resonance double-headed arrow (`<->`).
    Resonance,
    /// Blocked / no-reaction crossed forward arrow (`↛`).
    NoReaction,
}

/// Specification of one extensible chemical reaction arrow with optional above/below conditions.
#[derive(Debug, Clone, PartialEq)]
pub struct ChemArrowSpec {
    pub kind: EquilibriumArrowKind,
    /// Condition above arrow (e.g. catalyst `Pt`, heat `\Delta`, `h\nu`).
    pub above: Option<EqNode>,
    /// Condition below arrow (e.g. temperature/pressure `300 K, 1 atm`, solvent).
    pub below: Option<EqNode>,
    /// Minimum shaft length in pixels before auto-stretching to fit conditions.
    pub min_length_px: f64,
    pub color: Option<PaintColor>,
}

impl ChemArrowSpec {
    pub fn new(kind: EquilibriumArrowKind) -> Self {
        Self {
            kind,
            above: None,
            below: None,
            min_length_px: 26.0,
            color: None,
        }
    }

    pub fn with_above(mut self, node: EqNode) -> Self {
        self.above = Some(node);
        self
    }

    pub fn with_below(mut self, node: EqNode) -> Self {
        self.below = Some(node);
        self
    }

    pub fn with_conditions(mut self, above: Option<&str>, below: Option<&str>) -> Self {
        self.above = above.map(parse_math_snippet);
        self.below = below.map(parse_math_snippet);
        self
    }
}

/// One sequential term in a chemical reaction equation.
#[derive(Debug, Clone, PartialEq)]
pub enum ChemReactionTerm {
    Species(EqNode),
    Arrow(ChemArrowSpec),
}

/// Complete chemical reaction sequence (`reactants <=> [above][below] products`).
#[derive(Debug, Clone, PartialEq)]
pub struct ChemReactionSpec {
    pub terms: Vec<ChemReactionTerm>,
    pub term_gap_px: f64,
}

impl ChemReactionSpec {
    pub fn new(terms: Vec<ChemReactionTerm>) -> Self {
        Self {
            terms,
            term_gap_px: 6.0,
        }
    }

    /// Convenience builder for `lhs <arrow> rhs`.
    pub fn simple(lhs: &str, arrow: ChemArrowSpec, rhs: &str) -> Self {
        Self::new(vec![
            ChemReactionTerm::Species(parse_math_snippet(lhs)),
            ChemReactionTerm::Arrow(arrow),
            ChemReactionTerm::Species(parse_math_snippet(rhs)),
        ])
    }
}

/// Solved geometry of one chemical reaction arrow and its condition labels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChemArrowGeometry {
    pub kind: EquilibriumArrowKind,
    pub shaft_rect: RectPx,
    pub shaft_length_px: f64,
    pub above_rect: Option<RectPx>,
    pub below_rect: Option<RectPx>,
}

/// Complete solved layout and Paint IR v2 scene for a chemical reaction.
#[derive(Debug, Clone)]
pub struct ChemReactionLayout {
    pub term_rects: Vec<RectPx>,
    pub arrows: Vec<ChemArrowGeometry>,
    pub width_px: f64,
    pub height_px: f64,
    pub baseline_px: f64,
    pub math_axis_y_px: f64,
    pub layer_node: LayerNode,
    pub commands: Vec<PaintCommand>,
}

/// Internal laid-out chemical arrow block centered on its own math axis.
struct MeasuredChemArrow {
    kind: EquilibriumArrowKind,
    width_px: f64,
    above_axis_px: f64,
    below_axis_px: f64,
    shaft_length_px: f64,
    above_box: Option<EqLayoutBox>,
    below_box: Option<EqLayoutBox>,
    color: PaintColor,
}

fn measure_chem_arrow(spec: &ChemArrowSpec, ctx: &MathStyleContext) -> MeasuredChemArrow {
    let em = ctx.effective_font_size_px();
    let cond_ctx = ctx.with_style(MathStyle::Script);
    let color = spec.color.unwrap_or(ctx.foreground);
    let cond_margin = (em * 0.45).clamp(5.0, 12.0);
    let v_gap = (em * 0.22).clamp(2.5, 5.0);

    let above_box = spec.above.as_ref().map(|n| layout_expr_box(n, &cond_ctx));
    let below_box = spec.below.as_ref().map(|n| layout_expr_box(n, &cond_ctx));

    let max_cond_w = above_box
        .as_ref()
        .map_or(0.0, |b| sanitize_dim(b.width))
        .max(below_box.as_ref().map_or(0.0, |b| sanitize_dim(b.width)));

    let min_len = sanitize_dim(spec.min_length_px).max(em * 1.5);
    let shaft_len = min_len.max(max_cond_w + 2.0 * cond_margin);
    let half_band = match spec.kind {
        EquilibriumArrowKind::Equilibrium
        | EquilibriumArrowKind::EquilibriumForwardBiased
        | EquilibriumArrowKind::EquilibriumBackwardBiased => (em * 0.24).clamp(3.0, 6.0),
        _ => (em * 0.18).clamp(2.5, 5.0),
    };

    let above_axis = half_band
        + above_box
            .as_ref()
            .map_or(0.0, |b| sanitize_dim(b.height) + v_gap);
    let below_axis = half_band
        + below_box
            .as_ref()
            .map_or(0.0, |b| sanitize_dim(b.height) + v_gap);

    MeasuredChemArrow {
        kind: spec.kind,
        width_px: shaft_len,
        above_axis_px: above_axis,
        below_axis_px: below_axis,
        shaft_length_px: shaft_len,
        above_box,
        below_box,
        color,
    }
}

fn emit_chem_arrow(
    m: &MeasuredChemArrow,
    x: f64,
    axis_y: f64,
    ctx: &MathStyleContext,
    out: &mut Vec<PaintCommand>,
) -> ChemArrowGeometry {
    let em = ctx.effective_font_size_px();
    let sw = (ctx.rule_thickness_px() * 1.05).clamp(0.85, 2.0);
    let head_len = (em * 0.34).clamp(4.5, 8.5);
    let head_hw = head_len * 0.48;
    let x1 = x;
    let x2 = x + m.shaft_length_px;
    let v_gap = (em * 0.22).clamp(2.5, 5.0);

    let half_band = match m.kind {
        EquilibriumArrowKind::Equilibrium
        | EquilibriumArrowKind::EquilibriumForwardBiased
        | EquilibriumArrowKind::EquilibriumBackwardBiased => (em * 0.24).clamp(3.0, 6.0),
        _ => (em * 0.18).clamp(2.5, 5.0),
    };

    match m.kind {
        EquilibriumArrowKind::Forward | EquilibriumArrowKind::NoReaction => {
            out.push(stroke_line_cmd(
                x1,
                axis_y,
                x2 - sw,
                axis_y,
                round_stroke(sw),
                m.color,
                BorderLineStyle::Solid,
            ));
            emit_horizontal_arrowhead(x2, axis_y, 1.0, head_len, head_hw, m.color, out);
            if m.kind == EquilibriumArrowKind::NoReaction {
                let mx = 0.5 * (x1 + x2);
                let s = (em * 0.25).clamp(3.5, 6.5);
                out.push(stroke_line_cmd(
                    mx - s * 0.6,
                    axis_y + s,
                    mx + s * 0.6,
                    axis_y - s,
                    round_stroke(sw * 1.1),
                    m.color,
                    BorderLineStyle::Solid,
                ));
            }
        }
        EquilibriumArrowKind::Backward => {
            out.push(stroke_line_cmd(
                x1 + sw,
                axis_y,
                x2,
                axis_y,
                round_stroke(sw),
                m.color,
                BorderLineStyle::Solid,
            ));
            emit_horizontal_arrowhead(x1, axis_y, -1.0, head_len, head_hw, m.color, out);
        }
        EquilibriumArrowKind::Resonance => {
            out.push(stroke_line_cmd(
                x1 + sw,
                axis_y,
                x2 - sw,
                axis_y,
                round_stroke(sw),
                m.color,
                BorderLineStyle::Solid,
            ));
            emit_horizontal_arrowhead(x1, axis_y, -1.0, head_len, head_hw, m.color, out);
            emit_horizontal_arrowhead(x2, axis_y, 1.0, head_len, head_hw, m.color, out);
        }
        EquilibriumArrowKind::Equilibrium
        | EquilibriumArrowKind::EquilibriumForwardBiased
        | EquilibriumArrowKind::EquilibriumBackwardBiased => {
            let sep = (sw * 1.9).clamp(1.8, 3.6);
            let y_top = axis_y - sep;
            let y_bot = axis_y + sep;
            let (top_x1, top_x2, bot_x1, bot_x2) = match m.kind {
                EquilibriumArrowKind::Equilibrium => (x1, x2, x1, x2),
                EquilibriumArrowKind::EquilibriumForwardBiased => {
                    let inset = m.shaft_length_px * 0.22;
                    (x1, x2, x1 + inset, x2 - inset)
                }
                EquilibriumArrowKind::EquilibriumBackwardBiased => {
                    let inset = m.shaft_length_px * 0.22;
                    (x1 + inset, x2 - inset, x1, x2)
                }
                _ => unreachable!(),
            };

            // Upper right-pointing half-harpoon.
            out.push(stroke_line_cmd(
                top_x1,
                y_top,
                top_x2,
                y_top,
                round_stroke(sw),
                m.color,
                BorderLineStyle::Solid,
            ));
            let mut top_barb = VectorPath::new();
            top_barb
                .move_to(top_x2, y_top)
                .line_to(top_x2 - head_len, y_top - head_hw);
            out.push(stroke_path_cmd(top_barb, round_stroke(sw), m.color));

            // Lower left-pointing half-harpoon.
            out.push(stroke_line_cmd(
                bot_x1,
                y_bot,
                bot_x2,
                y_bot,
                round_stroke(sw),
                m.color,
                BorderLineStyle::Solid,
            ));
            let mut bot_barb = VectorPath::new();
            bot_barb
                .move_to(bot_x1, y_bot)
                .line_to(bot_x1 + head_len, y_bot + head_hw);
            out.push(stroke_path_cmd(bot_barb, round_stroke(sw), m.color));
        }
    }

    let above_rect = m.above_box.as_ref().map(|bx| {
        let ax = x + (m.shaft_length_px - bx.width) * 0.5;
        let ay = axis_y - half_band - v_gap - bx.height;
        out.extend(emit_layout_box_cmds(bx, ax, ay));
        make_rect(ax, ay, bx.width, bx.height)
    });

    let below_rect = m.below_box.as_ref().map(|bx| {
        let bx_x = x + (m.shaft_length_px - bx.width) * 0.5;
        let bx_y = axis_y + half_band + v_gap;
        out.extend(emit_layout_box_cmds(bx, bx_x, bx_y));
        make_rect(bx_x, bx_y, bx.width, bx.height)
    });

    ChemArrowGeometry {
        kind: m.kind,
        shaft_rect: make_rect(x1, axis_y - half_band, m.shaft_length_px, 2.0 * half_band),
        shaft_length_px: m.shaft_length_px,
        above_rect,
        below_rect,
    }
}

fn emit_horizontal_arrowhead(
    tip_x: f64,
    tip_y: f64,
    dir: f64,
    len: f64,
    half_w: f64,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    let mut p = VectorPath::new();
    p.move_to(tip_x, tip_y)
        .line_to(tip_x - dir * len, tip_y - half_w)
        .line_to(tip_x - dir * len * 0.72, tip_y)
        .line_to(tip_x - dir * len, tip_y + half_w)
        .close();
    out.push(fill_path_cmd(p, color));
}

/// Lay out a complete chemical reaction sequence with math-axis-aligned species and equilibrium arrows.
pub fn layout_chem_reaction(spec: &ChemReactionSpec, ctx: &MathStyleContext) -> ChemReactionLayout {
    let em = ctx.effective_font_size_px();
    let axis_h = ctx.axis_height_px();
    let chem_ctx = ctx.with_font_style(crate::renderer::equation::EqFontStyle::Roman);
    let gap = sanitize_dim(spec.term_gap_px);

    enum MeasuredTerm {
        Species(EqLayoutBox),
        Arrow(MeasuredChemArrow),
    }

    let mut measured = Vec::with_capacity(spec.terms.len());
    let mut max_above_axis = em * 0.65;
    let mut max_below_axis = em * 0.55;

    for term in &spec.terms {
        match term {
            ChemReactionTerm::Species(node) => {
                let bx = layout_expr_box(node, &chem_ctx);
                let above = (bx.baseline - axis_h).max(0.0);
                let below = (bx.height - above).max(0.0);
                max_above_axis = max_above_axis.max(above);
                max_below_axis = max_below_axis.max(below);
                measured.push(MeasuredTerm::Species(bx));
            }
            ChemReactionTerm::Arrow(arrow) => {
                let ma = measure_chem_arrow(arrow, &chem_ctx);
                max_above_axis = max_above_axis.max(ma.above_axis_px);
                max_below_axis = max_below_axis.max(ma.below_axis_px);
                measured.push(MeasuredTerm::Arrow(ma));
            }
        }
    }

    let axis_y = max_above_axis;
    let baseline_y = axis_y + axis_h;
    let total_h = (max_above_axis + max_below_axis).max(em * 1.16);

    let mut commands = Vec::new();
    let mut term_rects = Vec::with_capacity(measured.len());
    let mut arrows = Vec::new();
    let mut cursor_x = 0.0_f64;

    for (idx, term) in measured.into_iter().enumerate() {
        if idx > 0 {
            cursor_x += gap;
        }
        match term {
            MeasuredTerm::Species(bx) => {
                let y = baseline_y - bx.baseline;
                commands.extend(emit_layout_box_cmds(&bx, cursor_x, y));
                term_rects.push(make_rect(cursor_x, y, bx.width, bx.height));
                cursor_x += bx.width;
            }
            MeasuredTerm::Arrow(ma) => {
                let geom = emit_chem_arrow(&ma, cursor_x, axis_y, &chem_ctx, &mut commands);
                term_rects.push(geom.shaft_rect);
                arrows.push(geom);
                cursor_x += ma.width_px;
            }
        }
    }

    let layer_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Equation),
            id: None,
            label: Some("chemical-reaction".to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(commands.clone())],
    };

    ChemReactionLayout {
        term_rects,
        arrows,
        width_px: cursor_x.max(em),
        height_px: total_h,
        baseline_px: baseline_y,
        math_axis_y_px: axis_y,
        layer_node,
        commands,
    }
}

// ---------------------------------------------------------------------------
// 6. Unified Composable `PhysicsExpr` & LaTeX Physics Macro Parser
// ---------------------------------------------------------------------------

/// Composable physics, tensor, derivation, and chemical reaction expression tree.
#[derive(Debug, Clone, PartialEq)]
pub enum PhysicsExpr {
    Node(EqNode),
    Dirac(DiracKind),
    Tensor(TensorSpec),
    FeynmanSlash(FeynmanSlashSpec),
    Annotated(AnnotatedExprSpec),
    ChemArrow(ChemArrowSpec),
    ChemReaction(ChemReactionSpec),
    /// Horizontal baseline-aligned sequence of mixed physics expressions.
    Row(Vec<PhysicsExpr>),
}

/// Complete laid-out physics expression with Paint IR v2 layer node.
#[derive(Debug, Clone)]
pub struct PhysicsLayout {
    pub width_px: f64,
    pub height_px: f64,
    pub baseline_px: f64,
    pub math_axis_y_px: f64,
    pub layer_node: LayerNode,
    pub commands: Vec<PaintCommand>,
}

/// Recursively lay out any [`PhysicsExpr`] into a baseline-aligned Paint IR v2 [`PhysicsLayout`].
pub fn layout_physics_expr(expr: &PhysicsExpr, ctx: &MathStyleContext) -> PhysicsLayout {
    let em = ctx.effective_font_size_px();
    let axis_h = ctx.axis_height_px();

    let (width_px, height_px, baseline_px, math_axis_y_px, commands) = match expr {
        PhysicsExpr::Node(node) => {
            let bx = layout_expr_box(node, ctx);
            let cmds = emit_layout_box_cmds(&bx, 0.0, 0.0);
            let axis_y = (bx.baseline - axis_h).max(0.0);
            (bx.width, bx.height, bx.baseline, axis_y, cmds)
        }
        PhysicsExpr::Dirac(kind) => {
            let d = layout_dirac(kind, ctx);
            (
                d.width_px,
                d.height_px,
                d.baseline_px,
                d.math_axis_y_px,
                d.commands,
            )
        }
        PhysicsExpr::Tensor(spec) => {
            let t = layout_tensor(spec, ctx);
            let axis_y = (t.baseline_px - axis_h).max(0.0);
            (t.width_px, t.height_px, t.baseline_px, axis_y, t.commands)
        }
        PhysicsExpr::FeynmanSlash(spec) => {
            let f = layout_feynman_slash(spec, ctx);
            let axis_y = (f.baseline_px - axis_h).max(0.0);
            (f.width_px, f.height_px, f.baseline_px, axis_y, f.commands)
        }
        PhysicsExpr::Annotated(spec) => {
            let a = layout_annotated_expr(spec, ctx);
            let axis_y = (a.baseline_px - axis_h).max(0.0);
            (a.width_px, a.height_px, a.baseline_px, axis_y, a.commands)
        }
        PhysicsExpr::ChemArrow(spec) => {
            let m = measure_chem_arrow(spec, ctx);
            let mut cmds = Vec::new();
            let axis_y = m.above_axis_px;
            let _ = emit_chem_arrow(&m, 0.0, axis_y, ctx, &mut cmds);
            let h = (m.above_axis_px + m.below_axis_px).max(em * 1.16);
            (m.width_px, h, axis_y + axis_h, axis_y, cmds)
        }
        PhysicsExpr::ChemReaction(spec) => {
            let r = layout_chem_reaction(spec, ctx);
            (
                r.width_px,
                r.height_px,
                r.baseline_px,
                r.math_axis_y_px,
                r.commands,
            )
        }
        PhysicsExpr::Row(items) => {
            let gap = (em * 0.20).clamp(2.0, 5.0);
            let parts: Vec<PhysicsLayout> = items
                .iter()
                .map(|it| layout_physics_expr(it, ctx))
                .collect();
            let max_asc = parts
                .iter()
                .map(|p| p.baseline_px.max(0.0))
                .fold(em * 0.86, f64::max);
            let max_desc = parts
                .iter()
                .map(|p| (p.height_px - p.baseline_px).max(0.0))
                .fold(em * 0.28, f64::max);

            let mut cmds = Vec::new();
            let mut cursor_x = 0.0_f64;
            for (idx, part) in parts.into_iter().enumerate() {
                if idx > 0 {
                    cursor_x += gap;
                }
                let dy = max_asc - part.baseline_px;
                cmds.extend(translate_commands(&part.commands, cursor_x, dy));
                cursor_x += part.width_px;
            }
            let total_h = max_asc + max_desc;
            let axis_y = (max_asc - axis_h).max(0.0);
            (cursor_x, total_h, max_asc, axis_y, cmds)
        }
    };

    let layer_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Equation),
            id: None,
            label: Some("physics-tensor".to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(commands.clone())],
    };

    PhysicsLayout {
        width_px: width_px.max(1.0),
        height_px: height_px.max(1.0),
        baseline_px,
        math_axis_y_px,
        layer_node,
        commands,
    }
}

/// Parse standalone LaTeX physics/derivation macros (`\bra`, `\ket`, `\braket`, `\mel`,
/// `\ketbra`, `\slashed`, `\boxed`, `\cancel`, `\bcancel`, `\xcancel`, `\cancelto`, `\colorbox`)
/// into a [`PhysicsExpr`].
pub fn parse_latex_physics_macro(input: &str) -> Option<PhysicsExpr> {
    let t = input.trim();
    if let Some(after) = t.strip_prefix("\\bra")
        && !after.starts_with("ket")
        && let Some((a, rem)) = take_braced_arg(after.trim_start())
        && rem.trim().is_empty()
    {
        return Some(PhysicsExpr::Dirac(DiracKind::Bra(latex_to_ast(&a))));
    }
    if let Some(after) = t.strip_prefix("\\ket")
        && !after.starts_with("bra")
        && let Some((a, rem)) = take_braced_arg(after.trim_start())
        && rem.trim().is_empty()
    {
        return Some(PhysicsExpr::Dirac(DiracKind::Ket(latex_to_ast(&a))));
    }
    if let Some(after) = t.strip_prefix("\\braket")
        && let Some((a, rem1)) = take_braced_arg(after.trim_start())
        && let Some((b, rem2)) = take_braced_arg(rem1.trim_start())
        && rem2.trim().is_empty()
    {
        return Some(PhysicsExpr::Dirac(DiracKind::BraKet(
            latex_to_ast(&a),
            latex_to_ast(&b),
        )));
    }
    if let Some(after) = t.strip_prefix("\\mel")
        && let Some((a, rem1)) = take_braced_arg(after.trim_start())
        && let Some((op, rem2)) = take_braced_arg(rem1.trim_start())
        && let Some((b, rem3)) = take_braced_arg(rem2.trim_start())
        && rem3.trim().is_empty()
    {
        return Some(PhysicsExpr::Dirac(DiracKind::MatrixElement(
            latex_to_ast(&a),
            latex_to_ast(&op),
            latex_to_ast(&b),
        )));
    }
    if let Some(after) = t.strip_prefix("\\ketbra")
        && let Some((a, rem1)) = take_braced_arg(after.trim_start())
        && let Some((b, rem2)) = take_braced_arg(rem1.trim_start())
        && rem2.trim().is_empty()
    {
        return Some(PhysicsExpr::Dirac(DiracKind::OuterProduct(
            latex_to_ast(&a),
            latex_to_ast(&b),
        )));
    }
    if let Some(after) = t.strip_prefix("\\slashed")
        && let Some((a, rem)) = take_braced_arg(after.trim_start())
        && rem.trim().is_empty()
    {
        return Some(PhysicsExpr::FeynmanSlash(FeynmanSlashSpec::new(
            latex_to_ast(&a),
        )));
    }
    if let Some(after) = t.strip_prefix("\\boxed")
        && let Some((a, rem)) = take_braced_arg(after.trim_start())
        && rem.trim().is_empty()
    {
        return Some(PhysicsExpr::Annotated(AnnotatedExprSpec::boxed(
            latex_to_ast(&a),
        )));
    }
    if let Some(after) = t.strip_prefix("\\cancelto")
        && let Some((val, rem1)) = take_braced_arg(after.trim_start())
        && let Some((body, rem2)) = take_braced_arg(rem1.trim_start())
        && rem2.trim().is_empty()
    {
        return Some(PhysicsExpr::Annotated(AnnotatedExprSpec::cancel(
            latex_to_ast(&body),
            Some(latex_to_ast(&val)),
        )));
    }
    if let Some(after) = t.strip_prefix("\\cancel")
        && let Some((body, rem)) = take_braced_arg(after.trim_start())
        && rem.trim().is_empty()
    {
        return Some(PhysicsExpr::Annotated(AnnotatedExprSpec::cancel(
            latex_to_ast(&body),
            None,
        )));
    }
    if let Some(after) = t.strip_prefix("\\bcancel")
        && let Some((body, rem)) = take_braced_arg(after.trim_start())
        && rem.trim().is_empty()
    {
        return Some(PhysicsExpr::Annotated(AnnotatedExprSpec::bcancel(
            latex_to_ast(&body),
        )));
    }
    if let Some(after) = t.strip_prefix("\\xcancel")
        && let Some((body, rem)) = take_braced_arg(after.trim_start())
        && rem.trim().is_empty()
    {
        return Some(PhysicsExpr::Annotated(AnnotatedExprSpec::xcancel(
            latex_to_ast(&body),
        )));
    }
    if let Some(after) = t.strip_prefix("\\colorbox")
        && let Some((col_name, rem1)) = take_braced_arg(after.trim_start())
        && let Some((body, rem2)) = take_braced_arg(rem1.trim_start())
        && rem2.trim().is_empty()
    {
        let bg = parse_eq_color(col_name.trim())
            .map(PaintColor::from)
            .unwrap_or(PaintColor::rgb(255, 248, 196));
        return Some(PhysicsExpr::Annotated(AnnotatedExprSpec {
            body: latex_to_ast(&body),
            annotation: DerivationAnnotationKind::Colored {
                fg_color: PaintColor::BLACK,
                bg_color: Some(bg),
                padding_px: 3.5,
            },
        }));
    }
    None
}

fn parse_math_snippet(script: &str) -> EqNode {
    let t = script.trim();
    if t.is_empty() {
        EqNode::Row(Vec::new())
    } else if t.contains('\\') {
        latex_to_ast(t)
    } else {
        parse_equation(t)
    }
}

fn trailing_symbol_char(node: &EqNode) -> Option<char> {
    match node {
        EqNode::Symbol(s) | EqNode::Text(s) => s.chars().last(),
        EqNode::Row(items) => items.last().and_then(trailing_symbol_char),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. }
        | EqNode::Decorated { body, .. } => trailing_symbol_char(body),
        _ => None,
    }
}
