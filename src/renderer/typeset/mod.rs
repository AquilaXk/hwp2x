//! Deep Hancom Typesetting Engine (Wave 7A — Spec §1).
//!
//! Modular architecture:
//! - [`script`]: 7-script font dispatch (`Hangul`, `Latin`, `Hanja`, `Japanese`, `Other`, `Symbol`, `User`),
//!   per-script `ratio`/`spacing`/`rel_size`/`char_offset`, `use_kerning`, `use_font_space`,
//!   `auto_space_ea_en`/`auto_space_ea_num`, `condense`, Old Hangul Conjoining Jamo & Hancom PUA shaping.
//! - [`line_break`]: `BreakLatinWord`/`BreakNonLatinWord`, Kinsoku start/end prohibition + `ForbiddenChar`,
//!   soft hyphenation, variable per-line float segments `&[(f64, f64)]`, and `LINE_SEG` reconciliation.
//! - [`justify`]: `Left`, `Center`, `Right`, `Justify`, `Distribute` (배분 정렬), and `Divide` (나눔 정렬).
//! - [`tabs`]: `RichTabDef`/`RichTabStop` solver (`Left`/`Right`/`Center`/`Decimal`) + 18 leader styles.
//! - [`vertical`]: `tategaki` vertical writing, punctuation substitution, 90° Latin runs, `tate-chu-yoko`.
//! - [`ruby`]: Ruby / Dutmal (`덧말`) layout solver (`Top`/`Bottom`/`Center`, all alignments).
//! - [`bidi`]: Lightweight UAX #9 BiDi run resolver & neutral bracket mirroring.
//! - [`decorations`]: `TextDecorations` & concrete `PaintCommand` emitter (12+ underline/strikeout/overline
//!   shapes, `SymMark`, 6-style outline, `Drop`/`Continuous` shadow, `Emboss`/`Engrave`, `CharOverlap`).

pub mod bidi;
pub mod bidi_pro;
pub mod decorations;
pub mod intl;
pub mod justify;
pub mod line_break;
pub mod micro_pro;
pub mod optical;
pub mod ruby;
pub mod script;
pub mod tabs;
pub mod uax;
pub mod vert_pro;
pub mod vertical;

#[cfg(test)]
mod tests;

pub use bidi::{BidiClass, BidiDirection, BidiRun, ResolvedBidiLine, resolve_bidi_runs};
pub use decorations::{
    CharOverlapLayout, DecoratedRunGeometry, HANCOM_PRINT_QUANTUM_PX, build_outline_stroke_style,
    build_text_decorations, emit_char_overlap_commands, emit_decoration_commands,
    solve_char_overlap,
};
pub use justify::{AlignedLineMetrics, PositionedCluster, apply_line_alignment};
pub use line_break::{
    BrokenLine, KinsokuRules, LineBreakKind, LineSegReconcileOutcome, ReconciledLineAnchor,
    break_into_lines, break_into_lines_with_segments, can_break_between,
    compute_fresh_reflow_anchors, reconcile_with_line_segs,
};
pub use ruby::{RubyLayout, RubyPositionedFragment, solve_ruby_layout};
pub use script::{
    ClusterKind, GraphemeCluster, ResolvedScriptStyle, ShapedCluster, apply_condense_to_clusters,
    compute_auto_space_gap_px, hwp_to_px, pt_to_px, resolve_script_style,
    segment_grapheme_clusters, shape_text_run,
};
pub use tabs::{
    DEFAULT_TAB_INTERVAL_HWP, ResolvedTabPlacement, TabSegmentInput, emit_tab_leader_command,
    expand_tab_leader_to_primitives, model_to_paint_border_style, resolve_next_tab_stop,
    rich_tab_def, solve_legacy_tab_stop, solve_tab_stop,
};
pub use vertical::{
    VerticalColumn, VerticalGlyphOrientation, VerticalLayoutConfig, VerticalPositionedItem,
    VerticalSegment, emit_vertical_paint_commands, layout_vertical_segments, layout_vertical_text,
    vertical_punctuation_substitute,
};

use crate::model::{
    BorderLineStyle as ModelBorderStyle, DocInfo, DocInfoExt, InlineControl, ParaShape, Paragraph,
    RichTabDef, ScriptGroup, TabAlign,
};
use crate::paint::{PaintColor, PaintCommand};
use crate::renderer::font_env::FontEnvironment;

/// Shared document context for paragraph typesetting.
pub struct TypesetContext<'a> {
    pub doc_info: &'a DocInfo,
    pub doc_info_ext: Option<&'a DocInfoExt>,
    pub font_env: &'a FontEnvironment,
    pub kinsoku: KinsokuRules,
    pub default_tab_interval_px: f64,
    /// When `true`, ignore precomputed `LINE_SEG` records and always perform fresh reflow.
    pub paragraph_modified: bool,
}

impl<'a> TypesetContext<'a> {
    pub fn new(doc_info: &'a DocInfo, font_env: &'a FontEnvironment) -> Self {
        Self {
            doc_info,
            doc_info_ext: None,
            font_env,
            kinsoku: KinsokuRules::hancom_default(),
            default_tab_interval_px: hwp_to_px(DEFAULT_TAB_INTERVAL_HWP),
            paragraph_modified: false,
        }
    }

    pub fn with_doc_info_ext(mut self, ext: &'a DocInfoExt) -> Self {
        if let Some(ref fc) = ext.forbidden_chars {
            self.kinsoku = self.kinsoku.with_forbidden_char(fc);
        }
        self.doc_info_ext = Some(ext);
        self
    }

    /// Resolve `RichTabDef` for `tab_def_id`, preferring `DocInfoExt.rich_tab_defs` over flat `DocInfo.tab_defs`.
    pub fn resolve_tab_def(&self, tab_def_id: u16) -> RichTabDef {
        if let Some(ext) = self.doc_info_ext
            && let Some(td) = ext
                .rich_tab_defs
                .iter()
                .find(|t| t.id == tab_def_id)
                .or_else(|| ext.rich_tab_defs.get(tab_def_id as usize))
        {
            return td.clone();
        }
        self.doc_info
            .tab_defs
            .iter()
            .find(|t| t.id == tab_def_id)
            .or_else(|| self.doc_info.tab_defs.get(tab_def_id as usize))
            .map(RichTabDef::from)
            .unwrap_or_default()
    }
}

/// Resolved leader line span produced by a tab stop on a visual line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TabLeaderSpan {
    pub x1: f64,
    pub x2: f64,
    pub leader: ModelBorderStyle,
    pub font_size_px: f64,
    pub color: PaintColor,
}

/// A single fully-positioned visual line ready for painting or pagination.
#[derive(Debug, Clone, PartialEq)]
pub struct TypesetLine {
    pub broken: BrokenLine,
    pub aligned: AlignedLineMetrics,
    pub anchor: ReconciledLineAnchor,
    pub tab_leaders: Vec<TabLeaderSpan>,
    pub bidi_has_rtl: bool,
}

/// Complete typeset output for a `Paragraph`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypesetParagraph {
    pub para_shape: ParaShape,
    pub lines: Vec<TypesetLine>,
    pub reconcile_outcome: LineSegReconcileOutcome,
    pub total_height_px: f64,
}

/// Shape all runs of a `Paragraph` into a flat stream of `ShapedCluster`s.
pub fn shape_paragraph_clusters(
    para: &Paragraph,
    para_shape: &ParaShape,
    ctx: &TypesetContext<'_>,
) -> Vec<ShapedCluster> {
    let mut out = Vec::new();
    let mut logical_offset = 0usize;
    let mut prev_char: Option<char> = None;

    for run in &para.runs {
        let cs = ctx.doc_info.char_shape(run.char_shape_id);
        if !run.text.is_empty() {
            let mut shaped = shape_text_run(
                &run.text,
                run.char_shape_id,
                &cs,
                para_shape,
                ctx.doc_info,
                ctx.doc_info_ext,
                ctx.font_env,
                logical_offset,
                prev_char,
            );
            logical_offset += run.text.chars().count();
            prev_char = run.text.chars().last();
            out.append(&mut shaped);
        }

        if let Some(ref ctrl) = run.control {
            match ctrl {
                InlineControl::Tab => {
                    let style = resolve_script_style(
                        ctx.doc_info,
                        ctx.doc_info_ext,
                        ctx.font_env,
                        &cs,
                        ScriptGroup::Hangul,
                    );
                    out.push(ShapedCluster {
                        text: "\t".to_string(),
                        original_text: "\t".to_string(),
                        logical_start: logical_offset,
                        char_len: 1,
                        script: ScriptGroup::Hangul,
                        kind: ClusterKind::Tab,
                        char_shape_id: run.char_shape_id,
                        style,
                        glyph_advance_px: 0.0,
                        kerning_px: 0.0,
                        tracking_px: 0.0,
                        auto_space_before_px: 0.0,
                        extra_justify_px: 0.0,
                        condense_delta_px: 0.0,
                        inline_ascent_px: None,
                        inline_descent_px: None,
                    });
                    logical_offset += 1;
                    prev_char = None;
                }
                InlineControl::LineBreak => {
                    let style = resolve_script_style(
                        ctx.doc_info,
                        ctx.doc_info_ext,
                        ctx.font_env,
                        &cs,
                        ScriptGroup::Hangul,
                    );
                    out.push(ShapedCluster {
                        text: "\n".to_string(),
                        original_text: "\n".to_string(),
                        logical_start: logical_offset,
                        char_len: 1,
                        script: ScriptGroup::Hangul,
                        kind: ClusterKind::HardLineBreak,
                        char_shape_id: run.char_shape_id,
                        style,
                        glyph_advance_px: 0.0,
                        kerning_px: 0.0,
                        tracking_px: 0.0,
                        auto_space_before_px: 0.0,
                        extra_justify_px: 0.0,
                        condense_delta_px: 0.0,
                        inline_ascent_px: None,
                        inline_descent_px: None,
                    });
                    logical_offset += 1;
                    prev_char = None;
                }
                InlineControl::Field(field) => {
                    let txt = if !field.text.is_empty() {
                        &field.text
                    } else {
                        &field.instruction
                    };
                    if !txt.is_empty() {
                        let mut shaped = shape_text_run(
                            txt,
                            run.char_shape_id,
                            &cs,
                            para_shape,
                            ctx.doc_info,
                            ctx.doc_info_ext,
                            ctx.font_env,
                            logical_offset,
                            prev_char,
                        );
                        logical_offset += txt.chars().count();
                        prev_char = txt.chars().last();
                        out.append(&mut shaped);
                    }
                }
                _ => {}
            }
        }
    }

    out
}

/// Resolve tabs on a single broken line, mutating each `ClusterKind::Tab`'s `glyph_advance_px`
/// to the exact tab jump span, recording `TabLeaderSpan`s, and setting `has_tab_alignment_lock`
/// when a `Right`/`Center`/`Decimal` tab is encountered.
fn resolve_line_tabs(
    line: &mut BrokenLine,
    tab_def: &RichTabDef,
    para_shape: &ParaShape,
    ctx: &TypesetContext<'_>,
) -> Vec<TabLeaderSpan> {
    let mut leaders = Vec::new();
    let hanging_indent_px = (-hwp_to_px(para_shape.indent)).max(0.0);
    let mut cur_x = 0.0;
    let n = line.clusters.len();
    let mut i = 0usize;

    while i < n {
        if line.clusters[i].is_tab() {
            // Measure following segment up to next tab or end of line
            let seg_start = i + 1;
            let mut seg_end = seg_start;
            while seg_end < n && !line.clusters[seg_end].is_tab() {
                seg_end += 1;
            }
            let mut seg_w = 0.0;
            let mut pre_decimal: Option<f64> = None;
            for c in &line.clusters[seg_start..seg_end] {
                if pre_decimal.is_none() && c.primary_char() == Some('.') {
                    pre_decimal = Some(seg_w);
                }
                seg_w += c.total_advance_px();
            }
            let seg_input = TabSegmentInput {
                width_px: seg_w,
                width_before_decimal_px: pre_decimal,
            };
            let placed = solve_tab_stop(
                tab_def,
                cur_x,
                line.available_width_px,
                hanging_indent_px,
                ctx.default_tab_interval_px,
                &seg_input,
            );
            let jump_w = (placed.segment_start_x - cur_x).max(0.0);
            line.clusters[i].glyph_advance_px = jump_w;
            if matches!(
                placed.align,
                TabAlign::Right | TabAlign::Center | TabAlign::Decimal
            ) {
                line.has_tab_alignment_lock = true;
            }
            if placed.leader != ModelBorderStyle::None && jump_w > 0.5 {
                let cs = ctx.doc_info.char_shape(line.clusters[i].char_shape_id);
                leaders.push(TabLeaderSpan {
                    x1: line.slot_x + cur_x,
                    x2: line.slot_x + placed.segment_start_x,
                    leader: placed.leader,
                    font_size_px: line.clusters[i].style.effective_size_px,
                    color: PaintColor::from(cs.text_color),
                });
            }
            cur_x = placed.segment_start_x;
            i += 1;
        } else {
            cur_x += line.clusters[i].total_advance_px();
            i += 1;
        }
    }

    line.recompute_widths();
    leaders
}

/// Full end-to-end paragraph typesetting pipeline combining 7-script shaping, variable float-segment
/// line breaking with Kinsoku, tab stop resolution, justification/distribution, BiDi detection,
/// and `LINE_SEG` reconciliation.
pub fn typeset_paragraph(
    para: &Paragraph,
    ctx: &TypesetContext<'_>,
    line_segments: &[(f64, f64)],
) -> TypesetParagraph {
    let para_shape = ctx.doc_info.para_shape(para.para_shape_id);
    let tab_def = ctx.resolve_tab_def(para_shape.tab_def_id);
    let clusters = shape_paragraph_clusters(para, &para_shape, ctx);
    let total_logical_chars: usize = clusters.iter().map(|c| c.char_len).sum();

    let mut broken_lines =
        break_into_lines_with_segments(&clusters, line_segments, &para_shape, &ctx.kinsoku);

    let mut tab_leaders_per_line = Vec::with_capacity(broken_lines.len());
    let mut aligned_per_line = Vec::with_capacity(broken_lines.len());

    for line in &mut broken_lines {
        let leaders = resolve_line_tabs(line, &tab_def, &para_shape, ctx);
        let aligned = apply_line_alignment(line, &para_shape);
        tab_leaders_per_line.push(leaders);
        aligned_per_line.push(aligned);
    }

    let reconcile_outcome = reconcile_with_line_segs(
        &broken_lines,
        &para.line_segs,
        &para_shape,
        ctx.paragraph_modified,
        total_logical_chars,
    );

    let anchors = match &reconcile_outcome {
        LineSegReconcileOutcome::Reconciled { anchors } => anchors.clone(),
        LineSegReconcileOutcome::FreshReflow { anchors, .. } => anchors.clone(),
    };
    let fresh_fallback = compute_fresh_reflow_anchors(&broken_lines, &para_shape);

    let mut lines = Vec::with_capacity(broken_lines.len());
    for ((broken, aligned), tab_leaders) in broken_lines
        .into_iter()
        .zip(aligned_per_line)
        .zip(tab_leaders_per_line)
    {
        let idx = broken.line_index;
        let anchor = anchors
            .get(idx)
            .or_else(|| fresh_fallback.get(idx))
            .copied()
            .unwrap_or(ReconciledLineAnchor {
                line_index: idx,
                vpos_px: 0.0,
                line_height_px: 16.0,
                text_height_px: 13.3,
                baseline_distance_px: 11.5,
                line_spacing_px: 4.0,
                column_start_x_px: broken.slot_x,
                segment_width_px: broken.available_width_px,
                flags: 0,
            });
        let line_text: String = broken.clusters.iter().map(|c| c.text.as_str()).collect();
        let bidi_has_rtl = bidi::contains_rtl(&line_text);
        lines.push(TypesetLine {
            broken,
            aligned,
            anchor,
            tab_leaders,
            bidi_has_rtl,
        });
    }

    let total_height_px = lines
        .last()
        .map(|l| l.anchor.vpos_px + l.anchor.line_height_px + l.anchor.line_spacing_px)
        .unwrap_or(0.0);

    TypesetParagraph {
        para_shape,
        lines,
        reconcile_outcome,
        total_height_px,
    }
}

/// Emit `PaintCommand`s (tab leaders, decorations, and styled `DrawText` runs) for a single
/// [`TypesetLine`] at vertical offset `origin_y`.
pub fn emit_typeset_line_commands(
    line: &TypesetLine,
    origin_y: f64,
    doc_info: &DocInfo,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    let baseline_y = origin_y + line.anchor.vpos_px + line.anchor.baseline_distance_px;

    // 1. Tab leaders
    for leader in &line.tab_leaders {
        if let Some(cmd) = emit_tab_leader_command(
            leader.x1,
            leader.x2,
            baseline_y,
            leader.leader,
            leader.color,
            leader.font_size_px,
        ) {
            cmds.push(cmd);
        }
    }

    // 2. Group contiguous clusters sharing `(char_shape_id, font_id, script)` and no extra gap
    let visible_n = line.broken.visible_cluster_count();
    let mut i = 0usize;
    while i < visible_n {
        let first = &line.broken.clusters[i];
        if first.is_tab() || first.is_hard_break() || first.is_soft_hyphen() {
            i += 1;
            continue;
        }
        let start = i;
        let cs_id = first.char_shape_id;
        let font_id = first.style.font_id;
        let script = first.script;

        let mut text = String::new();
        let mut anchors: Vec<(f64, f64, bool)> = Vec::new();
        let run_x = line.aligned.positions[start].x;

        while i < visible_n {
            let c = &line.broken.clusters[i];
            if i > start
                && (c.char_shape_id != cs_id
                    || c.style.font_id != font_id
                    || c.script != script
                    || c.is_tab()
                    || c.is_hard_break()
                    || c.is_soft_hyphen()
                    || line.broken.clusters[i - 1].extra_justify_px.abs() > 0.05
                    || c.auto_space_before_px.abs() > 0.05)
            {
                break;
            }
            let pos = &line.aligned.positions[i];
            let glyph_y = baseline_y + c.style.baseline_shift_px;
            let visible = !c.is_whitespace() && !c.text.trim().is_empty();
            anchors.push((
                pos.x + pos.glyph_width_px * 0.5,
                glyph_y - c.ascent_px(),
                visible,
            ));
            text.push_str(&c.text);
            i += 1;
        }

        let last_pos = &line.aligned.positions[i - 1];
        let ink_w = ((last_pos.x + last_pos.glyph_width_px) - run_x).max(0.0);
        let cs = doc_info.char_shape(cs_id);
        let style = &first.style;
        let glyph_y = baseline_y + style.baseline_shift_px;

        let geom = DecoratedRunGeometry {
            text: &text,
            x: run_x,
            line_baseline_y: baseline_y,
            glyph_baseline_y: glyph_y,
            ink_width_px: ink_w,
            font_size_px: style.effective_size_px,
            ascent_px: first.ascent_px(),
            descent_px: first.descent_px(),
            bold: style.bold,
            ratio_percent: (style.ratio * 100.0).round() as u16,
            spacing_percent: style.spacing_percent,
            cluster_anchors: &anchors,
            vertical_mode: false,
        };

        let dec_cmds = emit_decoration_commands(&cs, &geom);
        let text_dec = build_text_decorations(&cs, &geom);
        cmds.extend(dec_cmds);
        cmds.push(PaintCommand::DrawText {
            x: run_x,
            y: glyph_y,
            text,
            font_family: style.font_family_css.clone(),
            font_resource_id: None,
            font_size_px: style.effective_size_px,
            bold: style.bold,
            italic: style.italic,
            color: PaintColor::from(cs.text_color),
            width_px: ink_w,
            ratio_percent: (style.ratio * 100.0).round() as u16,
            spacing_percent: style.spacing_percent,
            decorations: Box::new(text_dec),
            source_id: None,
            editor_only: false,
        });
    }

    cmds
}
