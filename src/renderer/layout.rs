use crate::emf;
use crate::model::{
    Alignment, BorderEdge, BorderLineKind, CharShape, DocInfo, FieldControl, FieldKind,
    FootnoteObject, HeadingKind, InlineControl, LineSpacingKind, ParaShape, Paragraph, ShapeKind,
    TabAlign, Table, TextWrapMode, VerticalAlign, VerticalTextMode,
};
use crate::ooxml_chart;
use crate::paint::{PaintOp, PathCmd, ReplayPlane};
use crate::renderer::fast_fmt::TextStyleBits;
use crate::renderer::font_env::FontEnvironment;
use crate::renderer::{equation, font_metrics};
use crate::units::ColorRef;
use base64::Engine;
use serde::{Deserialize, Serialize};

/// Output rendering profile: interactive `Screen` preview vs clean `Print`/PDF output.
/// Re-exported from [`crate::paint::RenderProfile`] so layout and paint share one canonical type.
pub use crate::paint::RenderProfile;

/// Horizontal/vertical avoidance zone reserved by a floating (`TopAndBottom` or `Square`/`Tight`)
/// shape, picture, textbox, or table on the current page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReservedZone {
    pub x_min: f64,
    pub x_max: f64,
    pub y_top: f64,
    pub y_bottom: f64,
    pub wrap_mode: TextWrapMode,
    /// When `true`, a body-wide `TopAndBottom` object reserves vertical space across all columns.
    pub all_columns: bool,
}

/// Push `cur_y` past any `TopAndBottom` reserved zone intersecting `[col_x0, col_x1]` (or marked `all_columns`).
pub fn advance_past_top_and_bottom_zones(
    zones: &[ReservedZone],
    col_x0: f64,
    col_x1: f64,
    cur_y: f64,
    block_h: f64,
) -> f64 {
    let mut y = cur_y;
    let h = block_h.max(1.0);
    for _ in 0..16 {
        let mut pushed = false;
        for z in zones {
            if z.wrap_mode != TextWrapMode::TopAndBottom {
                continue;
            }
            let horiz_overlap = z.all_columns || (z.x_min < col_x1 - 1.0 && z.x_max > col_x0 + 1.0);
            if !horiz_overlap {
                continue;
            }
            if y < z.y_bottom - 0.5 && (y + h) > z.y_top + 0.5 {
                y = z.y_bottom;
                pushed = true;
            }
        }
        if !pushed {
            break;
        }
    }
    y
}

/// Compute the available horizontal text slot `(slot_x, slot_w)` at vertical band `[line_y, line_y + line_h]`
/// beside any overlapping `Square` or `Tight` floating object. Returns `None` if the floating object
/// spans the entire column (requiring vertical push-down).
pub fn available_slot_for_line(
    zones: &[ReservedZone],
    col_x0: f64,
    col_w: f64,
    line_y: f64,
    line_h: f64,
) -> Option<(f64, f64)> {
    let col_x1 = col_x0 + col_w;
    let mut best_x0 = col_x0;
    let mut best_x1 = col_x1;

    for z in zones {
        if !matches!(z.wrap_mode, TextWrapMode::Square | TextWrapMode::Tight) {
            continue;
        }
        if line_y >= z.y_bottom - 0.5 || (line_y + line_h) <= z.y_top + 0.5 {
            continue;
        }
        if z.x_max <= best_x0 + 1.0 || z.x_min >= best_x1 - 1.0 {
            continue;
        }
        let left_gap = (z.x_min - best_x0).max(0.0);
        let right_gap = (best_x1 - z.x_max).max(0.0);
        const MIN_WRAP_SLOT: f64 = 36.0;
        if left_gap < MIN_WRAP_SLOT && right_gap < MIN_WRAP_SLOT {
            return None;
        }
        if right_gap >= left_gap {
            best_x0 = z.x_max.max(best_x0);
        } else {
            best_x1 = z.x_min.min(best_x1);
        }
    }

    let w = best_x1 - best_x0;
    if w < 24.0 { None } else { Some((best_x0, w)) }
}

/// Returns `true` if `y` lies vertically inside any active `Square`/`Tight` wrap zone in this column.
pub fn is_inside_square_wrap_zone(zones: &[ReservedZone], col_x0: f64, col_w: f64, y: f64) -> bool {
    let col_x1 = col_x0 + col_w;
    zones.iter().any(|z| {
        matches!(z.wrap_mode, TextWrapMode::Square | TextWrapMode::Tight)
            && z.x_min < col_x1 - 1.0
            && z.x_max > col_x0 + 1.0
            && y >= z.y_top - 1.0
            && y < z.y_bottom - 0.5
    })
}

/// Extract guide text from a Hancom ClickHere `command` string:
/// supports both HWP5 `Clickhere:set:...:Direction:wstring:<n>:<guide> ...`
/// and HWPX plain `;`-delimited commands (`GuideText;` with `\;` escapes).
pub fn extract_clickhere_guide(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pos) = trimmed.find("Direction:wstring:") {
        let rest = &trimmed[pos + "Direction:wstring:".len()..];
        if let Some(colon) = rest.find(':') {
            let len_str = &rest[..colon];
            let after = &rest[colon + 1..];
            if let Ok(char_len) = len_str.parse::<usize>() {
                let guide: String = after.chars().take(char_len).collect();
                if !guide.is_empty() {
                    return Some(guide);
                }
            }
        }
    }
    // Plain ';'-delimited HWPX ClickHere command (excluding bare "clickhere")
    if trimmed.contains(';') {
        let mut out = String::new();
        let mut chars = trimmed.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' && chars.peek() == Some(&';') {
                chars.next();
                out.push(';');
            } else if c == ';' {
                break;
            } else {
                out.push(c);
            }
        }
        let g = out.trim();
        if !g.is_empty() {
            return Some(g.to_string());
        }
    }
    None
}

/// Returns `true` when a `FieldControl` is an unmodified ClickHere instruction guide placeholder
/// that should be suppressed in `RenderProfile::Print` output while shown as a hint in `Screen` mode.
pub fn is_unmodified_clickhere_guide(field: &FieldControl) -> bool {
    if field.kind != FieldKind::ClickHere {
        return false;
    }
    let text_trim = field.text.trim();
    let instr_trim = field.instruction.trim();
    if text_trim.is_empty() {
        return true;
    }
    if !instr_trim.is_empty() && text_trim == instr_trim {
        return true;
    }
    if let Some(guide) = extract_clickhere_guide(&field.command)
        && !guide.is_empty()
        && text_trim == guide.trim()
    {
        return true;
    }
    false
}

#[derive(Debug, Clone)]
pub struct LaidOutBlock {
    pub height_px: f64,
    pub ops: Vec<(ReplayPlane, PaintOp)>,
    pub footnotes: Vec<FootnoteObject>,
    pub reserved_zones: Vec<ReservedZone>,
}

/// Stateful numbering counter per level (0..7) within a section.
#[derive(Debug, Clone, Default)]
pub struct NumberingState {
    counters: [u32; 8],
}

impl NumberingState {
    pub fn prefix_for(&mut self, ps: &ParaShape, doc_info: &DocInfo) -> Option<String> {
        match ps.heading_kind {
            HeadingKind::None => None,
            HeadingKind::Bullet => {
                let glyph = doc_info
                    .bullets
                    .iter()
                    .find(|b| b.id == ps.heading_id)
                    .or_else(|| doc_info.bullets.first())
                    .map(|b| b.glyph)
                    .unwrap_or('•');
                Some(format!("{glyph} "))
            }
            HeadingKind::Number | HeadingKind::Outline => {
                let lvl = usize::from(ps.heading_level).min(7);
                self.counters[lvl] += 1;
                for c in self.counters.iter_mut().skip(lvl + 1) {
                    *c = 0;
                }
                let fmt = doc_info
                    .numberings
                    .iter()
                    .find(|n| n.id == ps.heading_id)
                    .or_else(|| doc_info.numberings.first())
                    .and_then(|n| n.formats.get(lvl))
                    .map(String::as_str)
                    .unwrap_or("^1.");
                let mut rendered = fmt.to_string();
                for (k, &cnt) in self.counters.iter().enumerate().take(lvl + 1) {
                    let placeholder = format!("^{}", k + 1);
                    let num = cnt.max(1);
                    rendered = rendered.replace(&placeholder, &num.to_string());
                }
                if !rendered.ends_with(' ') {
                    rendered.push(' ');
                }
                Some(rendered)
            }
        }
    }
}

/// Character advance width in CSS px using cached OpenType/TTF metrics when available.
pub fn measure_char_px(ch: char, font_size_px: f64, cs: &CharShape) -> f64 {
    let ratio = f64::from(cs.ratio_percent.max(10)) / 100.0;
    let spacing = f64::from(cs.spacing_percent) / 100.0;
    let adv = font_metrics::measure_glyph_advance_px(ch, font_size_px, cs.bold);
    (adv * ratio) * (1.0 + spacing).max(0.4)
}

/// Measure text width in CSS px using cached OpenType advances, pair kerning,
/// Old Hangul Jamo composition, and Boxed-PUA full-width cells, matching `outline_text_run_styled`.
pub fn measure_text_px(text: &str, font_size_px: f64, cs: &CharShape) -> f64 {
    let ratio = f64::from(cs.ratio_percent.max(10)) / 100.0;
    let spacing_mult = (1.0 + f64::from(cs.spacing_percent) / 100.0).max(0.4);
    let mut total = 0.0;
    let mut prev: Option<char> = None;
    let mut in_hangul_syllable = false;

    for ch in text.chars() {
        if font_metrics::is_old_hangul_choseong(ch) {
            if !prev.is_some_and(font_metrics::is_old_hangul_choseong) {
                let adv = font_metrics::measure_glyph_advance_px(ch, font_size_px, cs.bold)
                    .max(font_size_px * 0.85);
                total += adv * ratio * spacing_mult;
            }
            in_hangul_syllable = true;
        } else if font_metrics::is_old_hangul_combining_jamo(ch) {
            if !in_hangul_syllable {
                let adv = font_metrics::measure_glyph_advance_px(ch, font_size_px, cs.bold)
                    .max(font_size_px * 0.85);
                total += adv * ratio * spacing_mult;
                in_hangul_syllable = true;
            }
        } else {
            in_hangul_syllable = false;
            if let Some(p) = prev {
                total += font_metrics::measure_kerning_px(p, ch, font_size_px, cs.bold) * ratio;
            }
            let adv = font_metrics::measure_glyph_advance_px(ch, font_size_px, cs.bold);
            let eff = if font_metrics::is_pua_char(ch) {
                adv.max(font_size_px * 0.85)
            } else {
                adv
            };
            total += eff * ratio * spacing_mult;
        }
        prev = Some(ch);
    }
    total
}

/// Resolve the exact OpenType baseline offset from line top in CSS px via `FontEnvironment`.
#[inline]
pub fn baseline_offset_for_font(
    doc_info: &DocInfo,
    font_id: u16,
    font_size_px: f64,
    bold: bool,
) -> f64 {
    let font_name = doc_info.font_name(font_id);
    FontEnvironment::default_system().baseline_offset_px(font_name, font_size_px, bold)
}

/// Korean/CJK Kinsoku (금칙처리): characters prohibited from starting a wrapped line (행두 금칙).
#[inline]
pub fn is_kinsoku_no_line_start(ch: char) -> bool {
    matches!(
        ch,
        '.' | ','
            | '!'
            | '?'
            | ')'
            | ']'
            | '}'
            | '】'
            | '」'
            | '』'
            | '》'
            | '〉'
            | '’'
            | '”'
            | ':'
            | ';'
            | '·'
            | '。'
            | '、'
            | '！'
            | '？'
            | '）'
            | '］'
            | '｝'
            | '%'
            | '％'
    )
}

/// Korean/CJK Kinsoku (금칙처리): characters prohibited from ending a wrapped line (행말 금칙).
#[inline]
pub fn is_kinsoku_no_line_end(ch: char) -> bool {
    matches!(
        ch,
        '(' | '[' | '{' | '【' | '「' | '『' | '《' | '〈' | '‘' | '“' | '（' | '［' | '｛'
    )
}

#[inline]
fn is_latin_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

#[derive(Clone, Copy)]
struct TabStopSpec {
    stop_px: f64,
    align: TabAlign,
    leader: BorderLineKind,
}

#[derive(Clone)]
struct SpanChunk {
    text: String,
    cs: CharShape,
    style_bits: TextStyleBits,
    font_css: String,
    font_size_px: f64,
    base_font_size_px: f64,
    width_px: f64,
    tab_spec: Option<TabStopSpec>,
    screen_only: bool,
}

/// Lay out a paragraph with full support for numbering/bullets, Kinsoku & word-boundary wrapping,
/// superscript/subscript baseline shifts, shadow text effects, exact tab stops (`Left`/`Right`/`Center`/`Decimal`)
/// & leaders, justify/distribute spacing, equations, pictures, shapes, textboxes, charts, EMFs, and footnotes.
pub fn layout_paragraph_text(
    para: &Paragraph,
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
) -> LaidOutBlock {
    layout_paragraph_with_context(
        para,
        doc_info,
        origin_x,
        origin_y,
        max_width_px,
        None,
        VerticalTextMode::Horizontal,
    )
}

/// Convenience entry point for laying out a paragraph under a specific `RenderProfile` (`Screen` vs `Print`).
pub fn layout_paragraph_for_profile(
    para: &Paragraph,
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
    profile: RenderProfile,
) -> LaidOutBlock {
    layout_paragraph_with_zones(
        para,
        doc_info,
        origin_x,
        origin_y,
        max_width_px,
        None,
        VerticalTextMode::Horizontal,
        profile,
        &[],
    )
}

pub fn layout_paragraph_with_context(
    para: &Paragraph,
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
    numbering_prefix: Option<&str>,
    vertical_mode: VerticalTextMode,
) -> LaidOutBlock {
    layout_paragraph_with_zones(
        para,
        doc_info,
        origin_x,
        origin_y,
        max_width_px,
        numbering_prefix,
        vertical_mode,
        RenderProfile::Screen,
        &[],
    )
}

/// Full-featured paragraph layout honoring `RenderProfile`, `LINE_SEG` wrap-zone geometry,
/// and page `ReservedZone` avoidance for floating `TopAndBottom` / `Square` objects.
#[allow(clippy::too_many_arguments)]
pub fn layout_paragraph_with_zones(
    para: &Paragraph,
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
    numbering_prefix: Option<&str>,
    vertical_mode: VerticalTextMode,
    profile: RenderProfile,
    active_zones: &[ReservedZone],
) -> LaidOutBlock {
    if vertical_mode != VerticalTextMode::Horizontal {
        return layout_vertical_paragraph(
            para,
            doc_info,
            origin_x,
            origin_y,
            max_width_px,
            vertical_mode,
        );
    }

    let ps = doc_info.para_shape(para.para_shape_id);
    let left_margin = ps.margin_left.to_px();
    let right_margin = ps.margin_right.to_px();
    let indent = ps.indent.to_px();
    let space_before = ps.space_before.to_px();
    let space_after = ps.space_after.to_px();
    let base_avail_w = (max_width_px - left_margin - right_margin).max(24.0);

    let default_fs = doc_info
        .char_shape(para.runs.first().map(|r| r.char_shape_id).unwrap_or(0))
        .base_size
        .to_px()
        .max(10.0);
    let est_line_h = compute_line_height(default_fs, &ps);

    // Precompute per-line horizontal slot (x_offset_from_margin, line_avail_w) combining
    // explicit `LINE_SEG` wrap-zone geometry and active page `Square`/`Tight` ReservedZones.
    let line_slot_for = |line_idx: usize, cur_y_approx: f64| -> (f64, f64) {
        if let Some(seg) = para.line_segs.get(line_idx) {
            let seg_x = seg.column_start_x.to_px().max(0.0);
            let seg_w = seg.segment_width.to_px();
            let is_wrap_seg = seg_x > 1.0 || (seg_w > 24.0 && seg_w < base_avail_w - 2.0);
            if is_wrap_seg && seg_w >= 24.0 {
                return (seg_x, seg_w.min(base_avail_w));
            }
        }
        if !active_zones.is_empty()
            && let Some((sx, sw)) = available_slot_for_line(
                active_zones,
                origin_x + left_margin,
                base_avail_w,
                cur_y_approx,
                est_line_h,
            )
        {
            return ((sx - (origin_x + left_margin)).max(0.0), sw);
        }
        (0.0, base_avail_w)
    };

    let mut ops: Vec<(ReplayPlane, PaintOp)> = Vec::new();
    let mut footnotes: Vec<FootnoteObject> = Vec::new();
    let mut new_zones: Vec<ReservedZone> = Vec::new();
    let mut y = origin_y + space_before;

    let mut lines: Vec<Vec<SpanChunk>> = vec![Vec::new()];
    let mut cur_line_w = indent.max(0.0);
    let mut last_tab_stop_px = 0.0f64;
    let mut deferred_blocks: Vec<LaidOutBlock> = Vec::new();
    let mut floating_non_flow_ops: Vec<(ReplayPlane, PaintOp)> = Vec::new();

    if let Some(prefix) = numbering_prefix {
        let cs0 = doc_info.char_shape(para.runs.first().map(|r| r.char_shape_id).unwrap_or(0));
        let fs = cs0.base_size.to_px().max(6.0);
        let fcss = doc_info.font_css(cs0.font_ids[0]).to_string();
        let line_w_cap = |idx: usize| line_slot_for(idx, y + (idx as f64) * est_line_h).1;
        let prev_lines = lines.len();
        append_wrapped_text(
            prefix,
            &cs0,
            &fcss,
            fs,
            fs,
            false,
            &line_w_cap,
            &mut lines,
            &mut cur_line_w,
        );
        if lines.len() != prev_lines {
            last_tab_stop_px = 0.0;
        }
    }

    for run in &para.runs {
        let cs = doc_info.char_shape(run.char_shape_id);
        let base_font_size_px = cs.base_size.to_px().max(6.0);
        let font_size_px = if cs.superscript || cs.subscript {
            (base_font_size_px * 0.72).max(6.0)
        } else {
            base_font_size_px
        };
        let font_css = doc_info.font_css(cs.font_ids[0]).to_string();
        let line_w_cap = |idx: usize| line_slot_for(idx, y + (idx as f64) * est_line_h).1;

        if !run.text.is_empty() {
            let prev_lines = lines.len();
            append_wrapped_text(
                &run.text,
                &cs,
                &font_css,
                font_size_px,
                base_font_size_px,
                false,
                &line_w_cap,
                &mut lines,
                &mut cur_line_w,
            );
            if lines.len() != prev_lines {
                last_tab_stop_px = 0.0;
            }
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) => {
                    let is_unmodified_guide = is_unmodified_clickhere_guide(f);
                    if is_unmodified_guide && profile == RenderProfile::Print {
                        // P0-9: Suppress unmodified ClickHere guide placeholder in Print/PDF mode
                        continue;
                    }
                    let extracted_guide = if f.text.is_empty() && f.instruction.is_empty() {
                        extract_clickhere_guide(&f.command)
                    } else {
                        None
                    };
                    let display: &str = if !f.text.is_empty() {
                        &f.text
                    } else if !f.instruction.is_empty() {
                        &f.instruction
                    } else if let Some(ref g) = extracted_guide {
                        g.as_str()
                    } else {
                        ""
                    };
                    if !display.is_empty() {
                        let mut field_cs = cs.clone();
                        if is_unmodified_guide {
                            // Subtle guide tint in Screen mode; tagged screen_only for Print filtering
                            field_cs.text_color = ColorRef::rgb(148, 163, 184);
                        }
                        let prev_lines = lines.len();
                        append_wrapped_text(
                            display,
                            &field_cs,
                            &font_css,
                            font_size_px,
                            base_font_size_px,
                            is_unmodified_guide,
                            &line_w_cap,
                            &mut lines,
                            &mut cur_line_w,
                        );
                        if lines.len() != prev_lines {
                            last_tab_stop_px = 0.0;
                        }
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    let marker = format!("{})", fn_obj.number);
                    let mut sup_cs = cs.clone();
                    sup_cs.superscript = true;
                    sup_cs.subscript = false;
                    let sup_fs = (base_font_size_px * 0.7).max(7.0);
                    let prev_lines = lines.len();
                    append_wrapped_text(
                        &marker,
                        &sup_cs,
                        &font_css,
                        sup_fs,
                        base_font_size_px,
                        false,
                        &line_w_cap,
                        &mut lines,
                        &mut cur_line_w,
                    );
                    if lines.len() != prev_lines {
                        last_tab_stop_px = 0.0;
                    }
                    footnotes.push((**fn_obj).clone());
                }
                InlineControl::Tab => {
                    let cur_avail = line_w_cap(lines.len().saturating_sub(1));
                    let search_x = cur_line_w.max(last_tab_stop_px);
                    let spec = next_tab_stop(search_x, cur_avail, ps.tab_def_id, doc_info);
                    last_tab_stop_px = spec.stop_px;
                    let provisional_w = if spec.align == TabAlign::Left {
                        (spec.stop_px - cur_line_w).max(8.0)
                    } else {
                        8.0
                    };
                    if let Some(last_line) = lines.last_mut() {
                        last_line.push(SpanChunk {
                            text: String::new(),
                            style_bits: TextStyleBits::from_char_shape(&cs),
                            cs: cs.clone(),
                            font_css: font_css.clone(),
                            font_size_px,
                            base_font_size_px,
                            width_px: provisional_w,
                            tab_spec: Some(spec),
                            screen_only: false,
                        });
                    }
                    cur_line_w += provisional_w;
                }
                InlineControl::LineBreak => {
                    lines.push(Vec::new());
                    cur_line_w = 0.0;
                    last_tab_stop_px = 0.0;
                }
                InlineControl::Equation(eq) => {
                    let eb = equation::layout_equation(
                        &eq.script,
                        eq.base_size.to_px().max(10.0),
                        eq.color,
                    );
                    let eq_x = origin_x + left_margin + ((base_avail_w - eb.width) / 2.0).max(0.0);
                    let mut shifted = Vec::new();
                    equation::offset_ops(&mut shifted, &eb.ops, eq_x, 2.0);
                    deferred_blocks.push(LaidOutBlock {
                        height_px: eb.height + 6.0,
                        ops: shifted
                            .into_iter()
                            .map(|o| (ReplayPlane::Body, o))
                            .collect(),
                        footnotes: Vec::new(),
                        reserved_zones: Vec::new(),
                    });
                }
                InlineControl::Picture(pic) => {
                    let raw_w = pic.width.to_px().max(24.0);
                    let raw_h = pic.height.to_px().max(24.0);
                    let (w, h) = if raw_w > base_avail_w {
                        let scale = base_avail_w / raw_w;
                        (base_avail_w, (raw_h * scale).max(16.0))
                    } else {
                        (raw_w, raw_h)
                    };
                    let plane = wrap_to_plane(pic.wrap_mode);
                    let px = origin_x + left_margin;
                    let mut b_ops = Vec::new();
                    if let Some(item) = doc_info.bin_data.iter().find(|b| b.id == pic.bin_item_id) {
                        let mime = match item.ext.to_lowercase().as_str() {
                            "jpg" | "jpeg" => "image/jpeg",
                            "gif" => "image/gif",
                            "svg" => "image/svg+xml",
                            _ => "image/png",
                        };
                        let encoded = base64::engine::general_purpose::STANDARD.encode(&item.data);
                        b_ops.push((
                            plane,
                            PaintOp::DrawImage {
                                x: px,
                                y: 2.0,
                                width: w,
                                height: h,
                                mime: mime.to_string(),
                                data_base64: encoded,
                            },
                        ));
                    } else if profile == RenderProfile::Screen {
                        // Missing image placeholder frame (Screen-only, suppressed in Print mode)
                        b_ops.push((
                            plane,
                            PaintOp::TextStyleHint {
                                ratio_percent: 100,
                                spacing_percent: 0,
                                screen_only: true,
                            },
                        ));
                        b_ops.push((
                            plane,
                            PaintOp::FillRect {
                                x: px,
                                y: 2.0,
                                width: w,
                                height: h,
                                color: ColorRef::rgb(241, 245, 249),
                            },
                        ));
                    }
                    push_wrapped_object_block(
                        pic.wrap_mode,
                        px,
                        w,
                        h,
                        raw_w > base_avail_w + 2.0,
                        b_ops,
                        &mut deferred_blocks,
                        &mut floating_non_flow_ops,
                        &mut new_zones,
                    );
                }
                InlineControl::TextBox(tb) => {
                    let raw_w = tb.width.to_px().max(40.0);
                    let w = raw_w.min(base_avail_w);
                    let pad = 8.0;
                    let inner_w = (w - pad * 2.0).max(20.0);
                    let mut ty = 2.0 + pad;
                    let mut inner_ops = Vec::new();
                    for cp in &tb.paragraphs {
                        let has_tbl = cp.tables().next().is_some();
                        if !has_tbl || !cp.plain_text().is_empty() {
                            let blk = layout_paragraph_for_profile(
                                cp,
                                doc_info,
                                origin_x + left_margin + pad,
                                ty,
                                inner_w,
                                profile,
                            );
                            ty += blk.height_px;
                            inner_ops.extend(blk.ops);
                        }
                        for nt in cp.tables() {
                            if nt.rows.is_empty() {
                                continue;
                            }
                            let all_rows: Vec<usize> = (0..nt.rows.len()).collect();
                            let top_m = nt.outer_margin.top.to_px();
                            let bot_m = nt.outer_margin.bottom.to_px();
                            let tbl_blk = layout_table_rows_inner(
                                nt,
                                &all_rows,
                                doc_info,
                                origin_x + left_margin + pad,
                                ty + top_m,
                                inner_w,
                                profile,
                                1,
                            );
                            ty += top_m + tbl_blk.height_px + bot_m;
                            inner_ops.extend(tbl_blk.ops);
                        }
                    }
                    let content_h = ty - 2.0 + pad;
                    let explicit_h = tb.height.to_px();
                    let h = if explicit_h >= 20.0 {
                        explicit_h
                    } else {
                        content_h.max(28.0)
                    };
                    let bx = origin_x + left_margin;
                    let bf = doc_info.border_fill(tb.border_fill_id);
                    let mut b_ops = Vec::new();
                    if let Some(bg) = bf.background_color {
                        b_ops.push((
                            ReplayPlane::BehindText,
                            PaintOp::FillRect {
                                x: bx,
                                y: 2.0,
                                width: w,
                                height: h,
                                color: bg,
                            },
                        ));
                    }
                    b_ops.push((
                        wrap_to_plane(tb.wrap_mode),
                        PaintOp::StrokePath {
                            cmds: vec![
                                PathCmd::MoveTo { x: bx, y: 2.0 },
                                PathCmd::LineTo { x: bx + w, y: 2.0 },
                                PathCmd::LineTo {
                                    x: bx + w,
                                    y: 2.0 + h,
                                },
                                PathCmd::LineTo { x: bx, y: 2.0 + h },
                                PathCmd::Close,
                            ],
                            width: 1.0,
                            color: ColorRef::BLACK,
                        },
                    ));
                    let overflows =
                        content_h > h + 0.5 || ops_overflow_rect(&inner_ops, 0.0, bx, 2.0, w, h);
                    if overflows {
                        push_clipped_plane_ops(&mut b_ops, &inner_ops, bx, 2.0, w, h, 0.0);
                    } else {
                        b_ops.extend(inner_ops);
                    }
                    push_wrapped_object_block(
                        tb.wrap_mode,
                        bx,
                        w,
                        h,
                        raw_w > base_avail_w + 2.0,
                        b_ops,
                        &mut deferred_blocks,
                        &mut floating_non_flow_ops,
                        &mut new_zones,
                    );
                }
                InlineControl::Shape(sh) => {
                    let raw_w = sh.width.to_px().max(20.0);
                    let w = raw_w.min(base_avail_w);
                    let h = sh.height.to_px().max(16.0);
                    let sx = origin_x + left_margin + sh.x_offset.to_px();
                    let sy = 2.0 + sh.y_offset.to_px();
                    let sw = sh.stroke_width.to_px().clamp(0.75, 4.0);
                    let plane = wrap_to_plane(sh.wrap_mode);
                    let mut b_ops = Vec::new();
                    match sh.kind {
                        ShapeKind::Ellipse | ShapeKind::Arc => {
                            b_ops.push((
                                plane,
                                PaintOp::DrawEllipse {
                                    cx: sx + w / 2.0,
                                    cy: sy + h / 2.0,
                                    rx: w / 2.0,
                                    ry: h / 2.0,
                                    fill: sh.fill_color,
                                    stroke: Some(sh.stroke_color),
                                    stroke_width: sw,
                                },
                            ));
                        }
                        ShapeKind::Line => {
                            b_ops.push((
                                plane,
                                PaintOp::StrokeLine {
                                    x1: sx,
                                    y1: sy + h / 2.0,
                                    x2: sx + w,
                                    y2: sy + h / 2.0,
                                    width: sw,
                                    color: sh.stroke_color,
                                    style: BorderLineKind::Solid,
                                },
                            ));
                        }
                        _ => {
                            if let Some(fc) = sh.fill_color {
                                b_ops.push((
                                    plane,
                                    PaintOp::FillRect {
                                        x: sx,
                                        y: sy,
                                        width: w,
                                        height: h,
                                        color: fc,
                                    },
                                ));
                            }
                            b_ops.push((
                                plane,
                                PaintOp::StrokePath {
                                    cmds: vec![
                                        PathCmd::MoveTo { x: sx, y: sy },
                                        PathCmd::LineTo { x: sx + w, y: sy },
                                        PathCmd::LineTo {
                                            x: sx + w,
                                            y: sy + h,
                                        },
                                        PathCmd::LineTo { x: sx, y: sy + h },
                                        PathCmd::Close,
                                    ],
                                    width: sw,
                                    color: sh.stroke_color,
                                },
                            ));
                        }
                    }
                    push_wrapped_object_block(
                        sh.wrap_mode,
                        sx,
                        w,
                        h + sh.y_offset.to_px().max(0.0),
                        raw_w > base_avail_w + 2.0,
                        b_ops,
                        &mut deferred_blocks,
                        &mut floating_non_flow_ops,
                        &mut new_zones,
                    );
                }
                InlineControl::Chart(chart) => {
                    let w = chart.width.to_px().min(base_avail_w).max(120.0);
                    let h = chart.height.to_px().max(80.0);
                    let chart_ops =
                        ooxml_chart::render_chart_ops(chart, origin_x + left_margin, 2.0, w, h);
                    deferred_blocks.push(LaidOutBlock {
                        height_px: h + 8.0,
                        ops: chart_ops
                            .into_iter()
                            .map(|o| (ReplayPlane::Body, o))
                            .collect(),
                        footnotes: Vec::new(),
                        reserved_zones: Vec::new(),
                    });
                }
                InlineControl::Emf(emf_obj) => {
                    let w = emf_obj.width.to_px().min(base_avail_w).max(40.0);
                    let h = emf_obj.height.to_px().max(30.0);
                    let mut b_ops = Vec::new();
                    if let Some(item) = doc_info
                        .bin_data
                        .iter()
                        .find(|b| b.id == emf_obj.bin_item_id)
                        && let Ok(parsed_ops) =
                            emf::parse_emf_to_ops(&item.data, origin_x + left_margin, 2.0, w, h)
                    {
                        b_ops.extend(parsed_ops.into_iter().map(|o| (ReplayPlane::Body, o)));
                    }
                    deferred_blocks.push(LaidOutBlock {
                        height_px: h + 6.0,
                        ops: b_ops,
                        footnotes: Vec::new(),
                        reserved_zones: Vec::new(),
                    });
                }
                _ => {}
            }
        }
    }

    // Emit BehindText / InFrontOfText floating objects anchored at paragraph top (zero flow height!)
    if !floating_non_flow_ops.is_empty() {
        offset_plane_ops(&mut ops, &floating_non_flow_ops, 0.0, y);
    }

    let text_start_y = y;
    if lines.len() == 1
        && lines[0].is_empty()
        && (!deferred_blocks.is_empty() || !floating_non_flow_ops.is_empty())
    {
        lines.clear();
    }
    let total_lines = lines.len();
    for (line_idx, line) in lines.iter_mut().enumerate() {
        let max_fs = line
            .iter()
            .map(|c| c.base_font_size_px.max(c.font_size_px))
            .fold(doc_info.char_shape(0).base_size.to_px().max(10.0), f64::max);
        let computed_line_h = compute_line_height(max_fs, &ps);
        let line_h = if let Some(seg) = para.line_segs.get(line_idx) {
            let seg_step = if let Some(next_seg) = para.line_segs.get(line_idx + 1)
                && next_seg.vpos.raw() > seg.vpos.raw()
            {
                (next_seg.vpos - seg.vpos).to_px()
            } else if seg.line_height.raw() > 0 {
                seg.line_height.to_px() + seg.line_spacing.to_px().max(0.0)
            } else {
                0.0
            };
            let min_allowed = if line.is_empty() { 1.0 } else { max_fs * 0.75 };
            if seg_step.is_finite() && seg_step >= min_allowed && seg_step <= max_fs * 6.0 {
                seg_step
            } else {
                computed_line_h
            }
        } else {
            computed_line_h
        };

        let (slot_dx, line_avail_w) = line_slot_for(line_idx, y);
        let line_indent = if line_idx == 0 { indent } else { 0.0 };

        // Resolve exact TabAlign::{Left, Right, Center, Decimal} widths on this line
        resolve_line_tabs(line, line_indent.max(0.0), line_avail_w);

        let line_w: f64 = line.iter().map(|c| c.width_px).sum();
        let line_has_tabs = line.iter().any(|c| c.tab_spec.is_some());
        let line_origin_x = origin_x + left_margin + slot_dx;
        let start_x = match ps.alignment {
            Alignment::Center if !line_has_tabs => {
                line_origin_x + ((line_avail_w - line_w) / 2.0).max(0.0)
            }
            Alignment::Right if !line_has_tabs => line_origin_x + (line_avail_w - line_w).max(0.0),
            _ => line_origin_x + line_indent,
        };

        // Extra spacing for justified non-final lines (disabled when explicit tab stops control x)
        let extra_gap = if matches!(ps.alignment, Alignment::Justify | Alignment::Distribute)
            && !line_has_tabs
            && line_idx + 1 < total_lines
            && line.len() > 1
            && line_avail_w > line_w
        {
            (line_avail_w - line_w) / ((line.len() - 1) as f64)
        } else {
            0.0
        };

        let line_ascender_px = line
            .iter()
            .filter(|c| !c.text.is_empty())
            .map(|c| {
                baseline_offset_for_font(
                    doc_info,
                    c.cs.font_ids[0],
                    c.base_font_size_px.max(c.font_size_px),
                    c.style_bits.is_bold(),
                )
            })
            .fold(0.0f64, f64::max);
        let default_baseline =
            baseline_offset_for_font(doc_info, doc_info.char_shape(0).font_ids[0], max_fs, false);
        let seg_baseline = para.line_segs.get(line_idx).and_then(|seg| {
            let bd = seg.baseline_distance.to_px();
            (seg.baseline_distance.raw() > 0
                && bd.is_finite()
                && bd >= max_fs * 0.5
                && bd <= line_h)
                .then_some(bd)
        });
        let baseline_y = y + if let Some(bd) = seg_baseline {
            bd
        } else if line_ascender_px > 0.0 {
            line_ascender_px
        } else {
            default_baseline
        };
        let mut x = start_x;
        for chunk in line.iter() {
            if let Some(tab) = chunk.tab_spec {
                if tab.leader != BorderLineKind::None && chunk.width_px > 6.0 {
                    ops.push((
                        ReplayPlane::Body,
                        PaintOp::StrokeLine {
                            x1: x + 2.0,
                            y1: baseline_y - 2.0,
                            x2: x + chunk.width_px - 2.0,
                            y2: baseline_y - 2.0,
                            width: 0.8,
                            color: chunk.cs.text_color,
                            style: tab.leader,
                        },
                    ));
                }
            } else if !chunk.text.is_empty() {
                if let Some(shade) = chunk.cs.shade_color {
                    ops.push((
                        ReplayPlane::BehindText,
                        PaintOp::FillRect {
                            x,
                            y,
                            width: chunk.width_px,
                            height: max_fs * 1.2,
                            color: shade,
                        },
                    ));
                }
                let sb = chunk.style_bits;
                let y_shift = if sb.is_sup() {
                    -max_fs * 0.35
                } else if sb.is_sub() {
                    max_fs * 0.22
                } else {
                    0.0
                };
                let text_y = baseline_y + y_shift;
                let needs_style_hint = chunk.cs.ratio_percent != 100
                    || chunk.cs.spacing_percent != 0
                    || chunk.screen_only;

                if sb.has_shadow() {
                    let offset = (chunk.font_size_px * 0.07).clamp(0.8, 2.2);
                    let shadow_color = ColorRef::rgb(
                        chunk.cs.text_color.r.saturating_add(140).min(192),
                        chunk.cs.text_color.g.saturating_add(140).min(196),
                        chunk.cs.text_color.b.saturating_add(140).min(202),
                    );
                    if needs_style_hint {
                        ops.push((
                            ReplayPlane::Body,
                            PaintOp::TextStyleHint {
                                ratio_percent: chunk.cs.ratio_percent,
                                spacing_percent: chunk.cs.spacing_percent,
                                screen_only: chunk.screen_only,
                            },
                        ));
                    }
                    ops.push((
                        ReplayPlane::Body,
                        PaintOp::TextRun {
                            x: x + offset,
                            y: text_y + offset,
                            text: chunk.text.clone(),
                            font_family: chunk.font_css.clone(),
                            font_size_px: chunk.font_size_px,
                            bold: sb.is_bold(),
                            italic: sb.is_italic(),
                            underline: false,
                            strikeout: false,
                            color: shadow_color,
                            width_px: chunk.width_px,
                        },
                    ));
                }
                if needs_style_hint {
                    ops.push((
                        ReplayPlane::Body,
                        PaintOp::TextStyleHint {
                            ratio_percent: chunk.cs.ratio_percent,
                            spacing_percent: chunk.cs.spacing_percent,
                            screen_only: chunk.screen_only,
                        },
                    ));
                }
                ops.push((
                    ReplayPlane::Body,
                    PaintOp::TextRun {
                        x,
                        y: text_y,
                        text: chunk.text.clone(),
                        font_family: chunk.font_css.clone(),
                        font_size_px: chunk.font_size_px,
                        bold: sb.is_bold(),
                        italic: sb.is_italic(),
                        underline: sb.has_underline(),
                        strikeout: sb.has_strikeout(),
                        color: chunk.cs.text_color,
                        width_px: chunk.width_px,
                    },
                ));
            }
            x += chunk.width_px + extra_gap;
        }
        y += line_h;
    }

    // Translate any `Square`/`Tight` floating zones registered relative to paragraph start
    for z in &mut new_zones {
        z.y_top += text_start_y;
        z.y_bottom += text_start_y;
    }

    // Place deferred block objects (equations, TopAndBottom pictures/shapes/textboxes, charts, EMFs)
    for blk in deferred_blocks {
        offset_plane_ops(&mut ops, &blk.ops, 0.0, y);
        for mut z in blk.reserved_zones {
            z.y_top += y;
            z.y_bottom += y;
            new_zones.push(z);
        }
        y += blk.height_px;
    }

    y += space_after;
    let has_only_non_flow = para.plain_text().is_empty()
        && lines.iter().all(Vec::is_empty)
        && !floating_non_flow_ops.is_empty()
        && new_zones.is_empty();
    let height_px = if has_only_non_flow {
        0.0
    } else if !para.line_segs.is_empty() {
        (y - origin_y).max(1.0)
    } else {
        (y - origin_y).max(14.0)
    };
    LaidOutBlock {
        height_px,
        ops,
        footnotes,
        reserved_zones: new_zones,
    }
}

#[allow(clippy::too_many_arguments)]
fn push_wrapped_object_block(
    wrap_mode: TextWrapMode,
    x: f64,
    w: f64,
    h: f64,
    all_columns: bool,
    ops: Vec<(ReplayPlane, PaintOp)>,
    deferred_blocks: &mut Vec<LaidOutBlock>,
    floating_non_flow_ops: &mut Vec<(ReplayPlane, PaintOp)>,
    new_zones: &mut Vec<ReservedZone>,
) {
    match wrap_mode {
        TextWrapMode::BehindText | TextWrapMode::InFrontOfText | TextWrapMode::Through => {
            // P0-7: BehindText and InFrontOfText NEVER consume flow height or reserve space
            floating_non_flow_ops.extend(ops);
        }
        TextWrapMode::Square | TextWrapMode::Tight => {
            // Paint anchored at paragraph top & register 2D Square wrap zone for side-by-side flow
            floating_non_flow_ops.extend(ops);
            new_zones.push(ReservedZone {
                x_min: x,
                x_max: x + w + 6.0,
                y_top: 0.0,
                y_bottom: h + 6.0,
                wrap_mode,
                all_columns: false,
            });
        }
        TextWrapMode::TopAndBottom => {
            deferred_blocks.push(LaidOutBlock {
                height_px: h + 6.0,
                ops,
                footnotes: Vec::new(),
                reserved_zones: vec![ReservedZone {
                    x_min: x,
                    x_max: x + w,
                    y_top: 0.0,
                    y_bottom: h + 6.0,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    all_columns,
                }],
            });
        }
    }
}

/// Resolve exact tab widths on a laid-out line for `TabAlign::{Left, Right, Center, Decimal}`.
fn resolve_line_tabs(line: &mut [SpanChunk], start_offset_px: f64, avail_w: f64) {
    if !line.iter().any(|c| c.tab_spec.is_some()) {
        return;
    }

    let mut cur_x = start_offset_px;
    let len = line.len();
    let mut i = 0;

    while i < len {
        if let Some(tab) = line[i].tab_spec {
            // Find the following text segment up to the next tab (or end of line)
            let seg_start = i + 1;
            let mut seg_end = seg_start;
            while seg_end < len && line[seg_end].tab_spec.is_none() {
                seg_end += 1;
            }
            let seg_w: f64 = line[seg_start..seg_end].iter().map(|c| c.width_px).sum();

            // Preserve explicit stop inside frame; only clamp if stop falls past avail_w
            let stop_x = tab.stop_px.min(avail_w);
            let target_x = match tab.align {
                TabAlign::Left => stop_x.max(cur_x + 4.0),
                TabAlign::Right => (stop_x - seg_w).max(cur_x + 4.0),
                TabAlign::Center => (stop_x - seg_w * 0.5).max(cur_x + 4.0),
                TabAlign::Decimal => {
                    let prefix_w = measure_decimal_prefix_px(&line[seg_start..seg_end]);
                    (stop_x - prefix_w).max(cur_x + 4.0)
                }
            };
            let gap = (target_x - cur_x).max(4.0);
            line[i].width_px = gap;
            cur_x += gap;
        } else {
            cur_x += line[i].width_px;
        }
        i += 1;
    }
}

/// Measure width of text preceding the first decimal point `'.'` in a tab segment
/// (or full segment width if no `'.'` is present).
fn measure_decimal_prefix_px(chunks: &[SpanChunk]) -> f64 {
    let mut acc = 0.0;
    for chunk in chunks {
        if let Some(dot_byte) = chunk.text.find('.') {
            let prefix = &chunk.text[..dot_byte];
            acc += measure_text_px(prefix, chunk.font_size_px, &chunk.cs);
            return acc;
        }
        acc += chunk.width_px;
    }
    acc
}

fn offset_plane_ops(
    dst: &mut Vec<(ReplayPlane, PaintOp)>,
    src: &[(ReplayPlane, PaintOp)],
    dx: f64,
    dy: f64,
) {
    let mut tmp = Vec::with_capacity(1);
    for (plane, op) in src {
        tmp.clear();
        equation::offset_ops(&mut tmp, std::slice::from_ref(op), dx, dy);
        for shifted in tmp.drain(..) {
            dst.push((*plane, shifted));
        }
    }
}

/// Check whether any paint op in `ops` (shifted vertically by `dy`) overflows the target clip rectangle.
fn ops_overflow_rect(
    ops: &[(ReplayPlane, PaintOp)],
    dy: f64,
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
) -> bool {
    let x_max = rx + rw + 0.5;
    let y_max = ry + rh + 0.5;
    let x_min = rx - 0.5;
    let y_min = ry - 0.5;

    for (_, op) in ops {
        let out = match op {
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                ..
            }
            | PaintOp::FillGradient {
                x,
                y,
                width,
                height,
                ..
            }
            | PaintOp::FillHatch {
                x,
                y,
                width,
                height,
                ..
            }
            | PaintOp::DrawImage {
                x,
                y,
                width,
                height,
                ..
            } => {
                *x < x_min
                    || (*y + dy) < y_min
                    || (*x + *width) > x_max
                    || (*y + dy + *height) > y_max
            }
            PaintOp::TextRun {
                x,
                y,
                width_px,
                font_size_px,
                ..
            } => {
                let top = *y + dy - *font_size_px * 0.9;
                let bot = *y + dy + *font_size_px * 0.2;
                *x < x_min || (*x + *width_px) > x_max || top < y_min || bot > y_max
            }
            PaintOp::RotatedTextRun { x, y, width_px, .. } => {
                *x < x_min || (*y + dy) < y_min || (*y + dy + *width_px) > y_max
            }
            PaintOp::StrokeLine { x1, y1, x2, y2, .. } => {
                x1.min(*x2) < x_min
                    || x1.max(*x2) > x_max
                    || (y1.min(*y2) + dy) < y_min
                    || (y1.max(*y2) + dy) > y_max
            }
            PaintOp::DrawEllipse {
                cx,
                cy,
                rx: erx,
                ry: ery,
                ..
            } => {
                (*cx - *erx) < x_min
                    || (*cx + *erx) > x_max
                    || (*cy + dy - *ery) < y_min
                    || (*cy + dy + *ery) > y_max
            }
            PaintOp::FillPath { cmds, .. } | PaintOp::StrokePath { cmds, .. } => {
                cmds.iter().any(|c| match *c {
                    PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } => {
                        x < x_min || x > x_max || (y + dy) < y_min || (y + dy) > y_max
                    }
                    PathCmd::QuadTo { x, y, .. } | PathCmd::CurveTo { x, y, .. } => {
                        x < x_min || x > x_max || (y + dy) < y_min || (y + dy) > y_max
                    }
                    PathCmd::Close => false,
                })
            }
            PaintOp::ClipRectPush { .. }
            | PaintOp::ClipPop
            | PaintOp::DebugBox { .. }
            | PaintOp::TextStyleHint { .. } => false,
        };
        if out {
            return true;
        }
    }
    false
}

/// Append `inner` ops (shifted by `dy`) wrapped in balanced `ClipRectPush`/`ClipPop` pairs on
/// every `ReplayPlane` present in `inner` so `build_page_layer_tree` preserves exact clip scoping.
fn push_clipped_plane_ops(
    dst: &mut Vec<(ReplayPlane, PaintOp)>,
    inner: &[(ReplayPlane, PaintOp)],
    clip_x: f64,
    clip_y: f64,
    clip_w: f64,
    clip_h: f64,
    dy: f64,
) {
    if inner.is_empty() {
        return;
    }
    let mut planes: Vec<ReplayPlane> = Vec::with_capacity(2);
    for (p, _) in inner {
        if !planes.contains(p) {
            planes.push(*p);
        }
    }
    for &p in &planes {
        dst.push((
            p,
            PaintOp::ClipRectPush {
                x: clip_x,
                y: clip_y,
                width: clip_w,
                height: clip_h,
            },
        ));
    }
    if dy.abs() > 1e-6 {
        offset_plane_ops(dst, inner, 0.0, dy);
    } else {
        dst.extend_from_slice(inner);
    }
    for &p in &planes {
        dst.push((p, PaintOp::ClipPop));
    }
}

#[inline]
fn is_vertical_latin_core(ch: char) -> bool {
    ch.is_ascii_graphic()
}

/// Segment vertical text into contiguous runs: `(segment_str, is_rotated_latin)`.
/// In `VerticalRotateLatin` mode, contiguous ASCII/Latin runs (including internal spaces between
/// ASCII words) are grouped and rotated 90° clockwise, while CJK/Hangul glyphs stay upright.
fn split_vertical_segments(text: &str, rotate_latin: bool) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let indices: Vec<(usize, char)> = text.char_indices().collect();
    let n = indices.len();
    let mut i = 0;

    while i < n {
        let (start_byte, ch) = indices[i];
        if rotate_latin && is_vertical_latin_core(ch) {
            let mut end_idx = i + 1;
            let mut last_graphic = end_idx;
            while end_idx < n {
                let c = indices[end_idx].1;
                if is_vertical_latin_core(c) {
                    end_idx += 1;
                    last_graphic = end_idx;
                } else if c == ' ' {
                    // Keep spaces inside a Latin phrase (e.g. "ABC 123") in the same rotated run
                    let mut look = end_idx + 1;
                    while look < n && indices[look].1 == ' ' {
                        look += 1;
                    }
                    if look < n && is_vertical_latin_core(indices[look].1) {
                        end_idx = look;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            let end_byte = if last_graphic < n {
                indices[last_graphic].0
            } else {
                text.len()
            };
            out.push((&text[start_byte..end_byte], true));
            i = last_graphic;
        } else if font_metrics::is_old_hangul_choseong(ch) {
            // Keep Old Hangul Jamo L+ V+ T* cluster upright as a single syllable unit
            let mut j = i + 1;
            while j < n && font_metrics::is_old_hangul_choseong(indices[j].1) {
                j += 1;
            }
            while j < n && font_metrics::is_old_hangul_combining_jamo(indices[j].1) {
                j += 1;
            }
            let end_byte = if j < n { indices[j].0 } else { text.len() };
            out.push((&text[start_byte..end_byte], false));
            i = j;
        } else {
            let end_byte = if i + 1 < n {
                indices[i + 1].0
            } else {
                text.len()
            };
            out.push((&text[start_byte..end_byte], false));
            i += 1;
        }
    }

    out
}

fn layout_vertical_paragraph(
    para: &Paragraph,
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
    mode: VerticalTextMode,
) -> LaidOutBlock {
    let cs0 = doc_info.char_shape(para.runs.first().map(|r| r.char_shape_id).unwrap_or(0));
    let fs0 = cs0.base_size.to_px().max(10.0);
    let col_step = fs0 * 1.5;
    let max_col_h = 260.0f64;
    let rotate_latin = mode == VerticalTextMode::VerticalRotateLatin;

    let mut ops = Vec::new();
    let mut col_x = origin_x + max_width_px - col_step;
    let mut cur_y = origin_y;
    let mut max_y = origin_y + fs0 * 1.25;

    for run in &para.runs {
        if run.text.is_empty() {
            continue;
        }
        let cs = doc_info.char_shape(run.char_shape_id);
        let sb = TextStyleBits::from_char_shape(&cs);
        let fs = cs.base_size.to_px().max(10.0);
        let font_css = doc_info.font_css(cs.font_ids[0]).to_string();
        let baseline_off = baseline_offset_for_font(doc_info, cs.font_ids[0], fs, sb.is_bold());
        let step_y = fs * 1.25;

        for (seg, is_rotated) in split_vertical_segments(&run.text, rotate_latin) {
            if is_rotated {
                let run_w = measure_text_px(seg, fs, &cs).max(fs * 0.5);
                if cur_y + run_w > origin_y + max_col_h && cur_y > origin_y {
                    cur_y = origin_y;
                    col_x -= col_step;
                    if col_x < origin_x {
                        break;
                    }
                }
                // Rotate 90 degrees clockwise around the vertical column center baseline
                let pivot_x = col_x + (fs - baseline_off).max(fs * 0.15);
                ops.push((
                    ReplayPlane::Body,
                    PaintOp::RotatedTextRun {
                        x: pivot_x,
                        y: cur_y,
                        text: seg.to_string(),
                        font_family: font_css.clone(),
                        font_size_px: fs,
                        bold: sb.is_bold(),
                        italic: sb.is_italic(),
                        underline: sb.has_underline(),
                        strikeout: sb.has_strikeout(),
                        color: cs.text_color,
                        width_px: run_w,
                        angle_deg: 90.0,
                    },
                ));
                cur_y += run_w + fs * 0.2;
                max_y = max_y.max(cur_y);
            } else {
                if cur_y + step_y > origin_y + max_col_h {
                    cur_y = origin_y;
                    col_x -= col_step;
                    if col_x < origin_x {
                        break;
                    }
                }
                ops.push((
                    ReplayPlane::Body,
                    PaintOp::TextRun {
                        x: col_x,
                        y: cur_y + baseline_off,
                        text: seg.to_string(),
                        font_family: font_css.clone(),
                        font_size_px: fs,
                        bold: sb.is_bold(),
                        italic: sb.is_italic(),
                        underline: sb.has_underline(),
                        strikeout: sb.has_strikeout(),
                        color: cs.text_color,
                        width_px: fs,
                    },
                ));
                cur_y += step_y;
                max_y = max_y.max(cur_y);
            }
        }
        if col_x < origin_x {
            break;
        }
    }

    LaidOutBlock {
        height_px: (max_y - origin_y).max(fs0 * 1.25),
        ops,
        footnotes: Vec::new(),
        reserved_zones: Vec::new(),
    }
}

fn wrap_to_plane(mode: TextWrapMode) -> ReplayPlane {
    match mode {
        TextWrapMode::BehindText => ReplayPlane::BehindText,
        TextWrapMode::InFrontOfText => ReplayPlane::InFrontOfText,
        _ => ReplayPlane::Body,
    }
}

/// Resolve the next explicit tab stop from `DocInfo::tab_defs` preserving explicit `Right`/`Center`/`Decimal`
/// stops inside the column/cell frame (only clamping when exceeding `avail_w`), or falling back to
/// `auto_tab_right` / default 40px stops.
fn next_tab_stop(cur_x: f64, avail_w: f64, tab_def_id: u16, doc_info: &DocInfo) -> TabStopSpec {
    if let Some(td) = doc_info
        .tab_defs
        .iter()
        .find(|t| t.id == tab_def_id)
        .or_else(|| doc_info.tab_defs.first())
    {
        for stop in &td.stops {
            let stop_px = stop.position.to_px();
            if stop_px > cur_x + 2.0 {
                return TabStopSpec {
                    stop_px: stop_px.min(avail_w),
                    align: stop.align,
                    leader: stop.leader,
                };
            }
        }
        if td.auto_tab_right && avail_w > cur_x + 4.0 {
            return TabStopSpec {
                stop_px: avail_w,
                align: TabAlign::Right,
                leader: BorderLineKind::None,
            };
        }
    }
    let default_tab = 40.0;
    let next_mult = ((cur_x / default_tab).floor() + 1.0) * default_tab;
    TabStopSpec {
        stop_px: next_mult.max(cur_x + 16.0),
        align: TabAlign::Left,
        leader: BorderLineKind::None,
    }
}

/// Split text into atomic breakable Kinsoku + word-boundary clusters (zero-copy slices):
/// - Opening punctuation (`is_kinsoku_no_line_end`) binds to the following character/word.
/// - Latin/numeric words (including internal numeric `.`/`,`) stay intact as one cluster.
/// - Closing punctuation (`is_kinsoku_no_line_start`) binds to the preceding character/word.
fn split_kinsoku_clusters(text: &str) -> Vec<&str> {
    let mut clusters = Vec::new();
    let indices: Vec<(usize, char)> = text.char_indices().collect();
    let n = indices.len();
    let mut i = 0;

    while i < n {
        let (start_byte, ch) = indices[i];
        if ch == '\n' {
            let end_byte = if i + 1 < n {
                indices[i + 1].0
            } else {
                text.len()
            };
            clusters.push(&text[start_byte..end_byte]);
            i += 1;
            continue;
        }
        if ch == ' ' || ch == '\t' {
            let end_byte = if i + 1 < n {
                indices[i + 1].0
            } else {
                text.len()
            };
            clusters.push(&text[start_byte..end_byte]);
            i += 1;
            continue;
        }

        let start_idx = i;
        // 1. Attach leading opening punctuation (no-line-end) to the following core.
        while i < n && is_kinsoku_no_line_end(indices[i].1) {
            i += 1;
        }

        // 2. Consume core (Latin/numeric word, Old Hangul Jamo L+ V+ T* cluster, or single CJK/other char).
        if i < n && indices[i].1 != '\n' && indices[i].1 != ' ' && indices[i].1 != '\t' {
            if is_latin_word_char(indices[i].1) {
                while i < n {
                    let cur = indices[i].1;
                    let is_num_sep = (cur == '.' || cur == ',')
                        && i + 1 < n
                        && indices[i + 1].1.is_ascii_digit();
                    if is_latin_word_char(cur) || is_num_sep {
                        i += 1;
                    } else {
                        break;
                    }
                }
            } else if font_metrics::is_old_hangul_choseong(indices[i].1) {
                while i < n && font_metrics::is_old_hangul_choseong(indices[i].1) {
                    i += 1;
                }
                while i < n && font_metrics::is_old_hangul_combining_jamo(indices[i].1) {
                    i += 1;
                }
            } else {
                i += 1;
            }
        } else if i == start_idx {
            // Guaranteed forward progress
            i += 1;
        }

        // 3. Attach trailing closing punctuation (no-line-start) to this cluster.
        while i < n && is_kinsoku_no_line_start(indices[i].1) {
            i += 1;
        }

        let end_byte = if i < n { indices[i].0 } else { text.len() };
        clusters.push(&text[start_byte..end_byte]);
    }

    clusters
}

fn measure_char_styled_px(
    ch: char,
    font_size_px: f64,
    cs: &CharShape,
    category: crate::renderer::font_env::FontCategory,
) -> f64 {
    let ratio = f64::from(cs.ratio_percent.max(10)) / 100.0;
    let spacing = f64::from(cs.spacing_percent) / 100.0;
    let adv = font_metrics::measure_glyph_advance_styled_px(
        ch,
        category,
        font_size_px,
        cs.bold,
        cs.italic,
    );
    (adv * ratio) * (1.0 + spacing).max(0.4)
}

fn measure_text_styled_px(
    text: &str,
    font_size_px: f64,
    cs: &CharShape,
    category: crate::renderer::font_env::FontCategory,
) -> f64 {
    let ratio = f64::from(cs.ratio_percent.max(10)) / 100.0;
    let spacing_mult = (1.0 + f64::from(cs.spacing_percent) / 100.0).max(0.4);
    let mut total = 0.0;
    let mut prev: Option<char> = None;
    let mut in_hangul_syllable = false;

    for ch in text.chars() {
        if font_metrics::is_old_hangul_choseong(ch) {
            if !prev.is_some_and(font_metrics::is_old_hangul_choseong) {
                let adv = font_metrics::measure_glyph_advance_styled_px(
                    ch,
                    category,
                    font_size_px,
                    cs.bold,
                    cs.italic,
                )
                .max(font_size_px * 0.85);
                total += adv * ratio * spacing_mult;
            }
            in_hangul_syllable = true;
        } else if font_metrics::is_old_hangul_combining_jamo(ch) {
            if !in_hangul_syllable {
                let adv = font_metrics::measure_glyph_advance_styled_px(
                    ch,
                    category,
                    font_size_px,
                    cs.bold,
                    cs.italic,
                )
                .max(font_size_px * 0.85);
                total += adv * ratio * spacing_mult;
                in_hangul_syllable = true;
            }
        } else {
            in_hangul_syllable = false;
            if let Some(p) = prev {
                total += font_metrics::measure_kerning_for_category_px(
                    p,
                    ch,
                    category,
                    font_size_px,
                    cs.bold,
                ) * ratio;
            }
            let adv = font_metrics::measure_glyph_advance_styled_px(
                ch,
                category,
                font_size_px,
                cs.bold,
                cs.italic,
            );
            let eff = if font_metrics::is_pua_char(ch) {
                adv.max(font_size_px * 0.85)
            } else {
                adv
            };
            total += eff * ratio * spacing_mult;
        }
        prev = Some(ch);
    }
    total
}

#[allow(clippy::too_many_arguments)]
fn append_wrapped_text<F>(
    text: &str,
    cs: &CharShape,
    font_css: &str,
    font_size_px: f64,
    base_font_size_px: f64,
    screen_only: bool,
    avail_w_for_line: &F,
    lines: &mut Vec<Vec<SpanChunk>>,
    cur_line_w: &mut f64,
) where
    F: Fn(usize) -> f64,
{
    let (_, font_category, _) = crate::renderer::font_env::classify_hancom_alias(font_css);
    let mut cur_str = String::new();
    let mut cur_w = 0.0;
    let style_bits = TextStyleBits::from_char_shape(cs);

    let flush_cur = |cur_str: &mut String,
                     cur_w: &mut f64,
                     lines: &mut Vec<Vec<SpanChunk>>,
                     cur_line_w: &mut f64| {
        if !cur_str.is_empty() {
            *cur_line_w += *cur_w;
            if let Some(last_line) = lines.last_mut() {
                last_line.push(SpanChunk {
                    text: std::mem::take(cur_str),
                    cs: cs.clone(),
                    style_bits,
                    font_css: font_css.to_string(),
                    font_size_px,
                    base_font_size_px,
                    width_px: *cur_w,
                    tab_spec: None,
                    screen_only,
                });
            }
            *cur_w = 0.0;
        }
    };

    for cluster in split_kinsoku_clusters(text) {
        if cluster == "\n" {
            flush_cur(&mut cur_str, &mut cur_w, lines, cur_line_w);
            lines.push(Vec::new());
            *cur_line_w = 0.0;
            continue;
        }

        // Avoid leading space right after an automatic line wrap
        if (cluster == " " || cluster == "\t")
            && cur_str.is_empty()
            && *cur_line_w == 0.0
            && lines.len() > 1
            && lines.last().is_some_and(Vec::is_empty)
        {
            continue;
        }

        let avail_w = avail_w_for_line(lines.len().saturating_sub(1)).max(24.0);
        let cluster_w = measure_text_styled_px(cluster, font_size_px, cs, font_category);
        let line_has_content =
            !cur_str.is_empty() || lines.last().is_some_and(|line| !line.is_empty());

        // Cross-run standalone closing punctuation: hang on current line instead of starting new line
        let starts_with_closing = cluster.chars().next().is_some_and(is_kinsoku_no_line_start);

        if *cur_line_w + cur_w + cluster_w <= avail_w || (starts_with_closing && line_has_content) {
            cur_str.push_str(cluster);
            cur_w += cluster_w;
            continue;
        }

        // Wrap to a new line if current line already has content
        if line_has_content {
            if cluster == " " || cluster == "\t" {
                flush_cur(&mut cur_str, &mut cur_w, lines, cur_line_w);
                lines.push(Vec::new());
                *cur_line_w = 0.0;
                continue;
            }
            flush_cur(&mut cur_str, &mut cur_w, lines, cur_line_w);
            lines.push(Vec::new());
            *cur_line_w = 0.0;
        }

        let next_avail_w = avail_w_for_line(lines.len().saturating_sub(1)).max(24.0);
        if cluster_w <= next_avail_w {
            cur_str.push_str(cluster);
            cur_w += cluster_w;
        } else {
            // Oversized cluster (e.g., long URL/word wider than avail_w): character-level fallback
            for ch in cluster.chars() {
                let cw = measure_char_styled_px(ch, font_size_px, cs, font_category);
                let cur_avail = avail_w_for_line(lines.len().saturating_sub(1)).max(24.0);
                if *cur_line_w + cur_w + cw > cur_avail
                    && (!cur_str.is_empty() || lines.last().is_some_and(|line| !line.is_empty()))
                    && !is_kinsoku_no_line_start(ch)
                {
                    flush_cur(&mut cur_str, &mut cur_w, lines, cur_line_w);
                    lines.push(Vec::new());
                    *cur_line_w = 0.0;
                }
                cur_str.push(ch);
                cur_w += cw;
            }
        }
    }

    flush_cur(&mut cur_str, &mut cur_w, lines, cur_line_w);
}

fn compute_line_height(font_size_px: f64, ps: &ParaShape) -> f64 {
    match ps.line_spacing_kind {
        LineSpacingKind::Percent => {
            font_size_px * (f64::from(ps.line_spacing_value.max(80)) / 100.0)
        }
        LineSpacingKind::Fixed => (f64::from(ps.line_spacing_value) / 75.0).max(font_size_px),
        LineSpacingKind::BetweenLines => {
            font_size_px + (f64::from(ps.line_spacing_value) / 75.0).max(0.0)
        }
        LineSpacingKind::AtLeast => {
            (f64::from(ps.line_spacing_value) / 75.0).max(font_size_px * 1.2)
        }
    }
}

fn compute_table_col_widths(table: &Table, cols: usize, total_w: f64) -> Vec<f64> {
    let default_col_w = total_w / (cols as f64);
    let mut hints: Vec<Option<f64>> = vec![None; cols];

    // Prefer a full unmerged row if present
    for row in &table.rows {
        if row.cells.len() == cols && row.cells.iter().all(|c| c.col_span <= 1) {
            let sum_raw: f64 = row.cells.iter().map(|c| c.width.to_px().max(10.0)).sum();
            if sum_raw > 0.0 {
                let scale = total_w / sum_raw;
                return row
                    .cells
                    .iter()
                    .map(|c| c.width.to_px().max(10.0) * scale)
                    .collect();
            }
        }
    }

    // Otherwise collect individual single-column width hints across all rows
    for row in &table.rows {
        for cell in &row.cells {
            if cell.col_span <= 1 {
                let c_idx = (cell.col as usize).min(cols - 1);
                if hints[c_idx].is_none() {
                    let w = cell.width.to_px();
                    if w >= 10.0 {
                        hints[c_idx] = Some(w);
                    }
                }
            }
        }
    }

    let raw: Vec<f64> = hints
        .into_iter()
        .map(|h| h.unwrap_or(default_col_w))
        .collect();
    let sum_raw: f64 = raw.iter().sum();
    if sum_raw > 0.0 {
        let scale = total_w / sum_raw;
        raw.into_iter().map(|w| w * scale).collect()
    } else {
        vec![default_col_w; cols]
    }
}

#[derive(Clone, Copy)]
struct FullCellOwner<'a> {
    origin_row: usize,
    origin_col: usize,
    orig_row_span: usize,
    orig_col_span: usize,
    cell: &'a crate::model::TableCell,
}

/// Build the full-table 2D cell ownership matrix `[logical_row][col]` so page-break slices
/// can reconstruct straddling `row_span` continuations cleanly without losing borders/backgrounds
/// or accidentally drawing covered cells.
fn build_full_table_owner_grid<'a>(
    table: &'a Table,
    cols: usize,
) -> Vec<Vec<Option<FullCellOwner<'a>>>> {
    let total_rows = table.rows.len();
    let mut grid: Vec<Vec<Option<FullCellOwner<'a>>>> = vec![vec![None; cols]; total_rows];

    for (r_idx, row) in table.rows.iter().enumerate() {
        for cell in &row.cells {
            let start_col = (cell.col as usize).min(cols - 1);
            if grid[r_idx][start_col].is_some() {
                continue;
            }
            let max_c_span = (cell.col_span.max(1) as usize).min(cols - start_col);
            let mut eff_c_span = 0usize;
            while eff_c_span < max_c_span && grid[r_idx][start_col + eff_c_span].is_none() {
                eff_c_span += 1;
            }
            if eff_c_span == 0 {
                continue;
            }
            let max_r_span = (cell.row_span.max(1) as usize).min(total_rows - r_idx);
            let mut eff_r_span = 1usize;
            while eff_r_span < max_r_span {
                let row_free = (start_col..start_col + eff_c_span)
                    .all(|c| grid[r_idx + eff_r_span][c].is_none());
                if !row_free {
                    break;
                }
                eff_r_span += 1;
            }
            let owner = FullCellOwner {
                origin_row: r_idx,
                origin_col: start_col,
                orig_row_span: eff_r_span,
                orig_col_span: eff_c_span,
                cell,
            };
            for row_slot in grid.iter_mut().skip(r_idx).take(eff_r_span) {
                for col_slot in row_slot.iter_mut().skip(start_col).take(eff_c_span) {
                    *col_slot = Some(owner);
                }
            }
        }
    }

    grid
}

/// Lay out a contiguous (or header-repeated) slice of table rows using a real 2D occupancy grid
/// supporting `row_span` + `col_span` merged cells, **straddling `row_span` page-break cuts**,
/// `VerticalAlign` (`Top`/`Center`/`Bottom`), and double/triple borders.
pub fn layout_table_rows(
    table: &Table,
    row_indices: &[usize],
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
) -> LaidOutBlock {
    layout_table_rows_with_profile(
        table,
        row_indices,
        doc_info,
        origin_x,
        origin_y,
        max_width_px,
        RenderProfile::Screen,
    )
}

/// Lay out a slice of table rows under a specific `RenderProfile` (`Screen` vs `Print`),
/// reconstructing straddling `row_span` continuations across page boundaries cleanly.
pub fn layout_table_rows_with_profile(
    table: &Table,
    row_indices: &[usize],
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
    profile: RenderProfile,
) -> LaidOutBlock {
    layout_table_rows_inner(
        table,
        row_indices,
        doc_info,
        origin_x,
        origin_y,
        max_width_px,
        profile,
        0,
    )
}

#[inline]
fn resolve_cell_pad(margin_hu: crate::units::HwpUnit, default_px: f64) -> f64 {
    if margin_hu.raw() >= 0 {
        margin_hu.to_px().clamp(0.0, 48.0)
    } else {
        default_px
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_table_rows_inner(
    table: &Table,
    row_indices: &[usize],
    doc_info: &DocInfo,
    origin_x: f64,
    origin_y: f64,
    max_width_px: f64,
    profile: RenderProfile,
    depth: usize,
) -> LaidOutBlock {
    let mut ops: Vec<(ReplayPlane, PaintOp)> = Vec::new();
    let total_w = table.width.to_px().min(max_width_px).max(40.0);
    let cols = usize::from(table.col_count.max(1));
    let num_slice_rows = row_indices.len();
    if num_slice_rows == 0 {
        return LaidOutBlock {
            height_px: 20.0,
            ops,
            footnotes: Vec::new(),
            reserved_zones: Vec::new(),
        };
    }

    let col_widths = compute_table_col_widths(table, cols, total_w);
    let mut col_x = Vec::with_capacity(cols + 1);
    let mut cur_x = origin_x;
    col_x.push(cur_x);
    for &w in &col_widths {
        cur_x += w;
        col_x.push(cur_x);
    }

    let full_owners = build_full_table_owner_grid(table, cols);

    struct PlacedCell<'a> {
        start_row: usize,
        row_span: usize,
        x: f64,
        w: f64,
        pad_t: f64,
        pad_b: f64,
        content_h: f64,
        req_h: f64,
        cell: &'a crate::model::TableCell,
        ops: Vec<(ReplayPlane, PaintOp)>,
    }

    // 2D occupancy grid [slice_row][col] handling both normal origins and straddling row_span continuations
    let mut occupied: Vec<Vec<bool>> = vec![vec![false; cols]; num_slice_rows];
    let mut placed: Vec<PlacedCell<'_>> = Vec::new();

    for (sr, &r_idx) in row_indices.iter().enumerate() {
        let Some(owner_row) = full_owners.get(r_idx) else {
            continue;
        };
        for c_idx in 0..cols {
            if occupied[sr][c_idx] {
                continue;
            }
            let Some(owner) = owner_row[c_idx] else {
                continue;
            };
            // Only emit from the leftmost column of the owning cell
            if owner.origin_col != c_idx {
                continue;
            }

            let is_straddle_continuation = owner.origin_row < r_idx;
            let eff_c_span = owner.orig_col_span.min(cols - c_idx);
            let remaining_logical_rows =
                (owner.origin_row + owner.orig_row_span).saturating_sub(r_idx);
            let mut eff_r_span = 1usize;
            while eff_r_span < remaining_logical_rows
                && sr + eff_r_span < num_slice_rows
                && row_indices[sr + eff_r_span] == r_idx + eff_r_span
            {
                let row_free = (c_idx..c_idx + eff_c_span).all(|cc| !occupied[sr + eff_r_span][cc]);
                if !row_free {
                    break;
                }
                eff_r_span += 1;
            }

            for occ_row in occupied.iter_mut().skip(sr).take(eff_r_span) {
                for occ_cell in occ_row.iter_mut().skip(c_idx).take(eff_c_span) {
                    *occ_cell = true;
                }
            }

            let cell = owner.cell;
            let cx = col_x[c_idx];
            let cw = col_x[c_idx + eff_c_span] - cx;
            // Honor explicit Hancom cell margins (e.g., 0.5mm = 1.88px top/bottom) without bloating
            let pad_l = resolve_cell_pad(cell.margin.left, 3.5);
            let pad_r = resolve_cell_pad(cell.margin.right, 3.5);
            let pad_t = resolve_cell_pad(cell.margin.top, 2.0);
            let pad_b = resolve_cell_pad(cell.margin.bottom, 2.0);
            let inner_w = (cw - pad_l - pad_r).max(12.0);

            let mut cy = 0.0;
            let mut cell_ops = Vec::new();
            let is_empty_explicit_height_cell = cell.height.raw() > 0
                && cell.paragraphs.iter().all(|p| {
                    p.plain_text().is_empty()
                        && p.tables().next().is_none()
                        && p.runs.iter().all(|r| r.control.is_none())
                });
            if !is_straddle_continuation && !is_empty_explicit_height_cell {
                for p in &cell.paragraphs {
                    let has_nested_tbl = p.tables().next().is_some();
                    let has_non_tbl = !p.plain_text().is_empty()
                        || p.runs.iter().any(|r| {
                            matches!(
                                r.control,
                                Some(
                                    InlineControl::Equation(_)
                                        | InlineControl::Picture(_)
                                        | InlineControl::Shape(_)
                                        | InlineControl::TextBox(_)
                                        | InlineControl::Chart(_)
                                        | InlineControl::Emf(_)
                                )
                            )
                        });
                    if has_non_tbl || !has_nested_tbl {
                        let blk = layout_paragraph_for_profile(
                            p,
                            doc_info,
                            cx + pad_l,
                            cy,
                            inner_w,
                            profile,
                        );
                        cy += blk.height_px;
                        cell_ops.extend(blk.ops);
                    }
                    if depth < 4 {
                        for nt in p.tables() {
                            if nt.rows.is_empty() {
                                continue;
                            }
                            let all_rows: Vec<usize> = (0..nt.rows.len()).collect();
                            let top_m = nt.outer_margin.top.to_px();
                            let bot_m = nt.outer_margin.bottom.to_px();
                            let tbl_blk = layout_table_rows_inner(
                                nt,
                                &all_rows,
                                doc_info,
                                cx + pad_l,
                                cy + top_m,
                                inner_w,
                                profile,
                                depth + 1,
                            );
                            cy += top_m + tbl_blk.height_px + bot_m;
                            cell_ops.extend(tbl_blk.ops);
                        }
                    }
                }
            }
            let content_h = cy;
            let min_h = if is_straddle_continuation {
                let per_row = if cell.height.raw() > 0 {
                    (cell.height.to_px() / (owner.orig_row_span.max(1) as f64)).max(1.0)
                } else {
                    14.0
                };
                per_row * (eff_r_span as f64)
            } else if cell.height.raw() > 0 {
                cell.height.to_px().max(1.0)
            } else {
                14.0
            };
            let req_h = (content_h + pad_t + pad_b).max(min_h);

            placed.push(PlacedCell {
                start_row: sr,
                row_span: eff_r_span,
                x: cx,
                w: cw,
                pad_t,
                pad_b,
                content_h,
                req_h,
                cell,
                ops: cell_ops,
            });
        }
    }

    // Pass 1: single-row cells determine baseline row heights
    let mut row_heights = vec![1.0f64; num_slice_rows];
    for pc in &placed {
        if pc.row_span == 1 {
            row_heights[pc.start_row] = row_heights[pc.start_row].max(pc.req_h);
        }
    }

    // Pass 2: multi-row spanned cells distribute any height deficit across spanned rows
    let mut spanned_indices: Vec<usize> = placed
        .iter()
        .enumerate()
        .filter(|(_, pc)| pc.row_span > 1)
        .map(|(i, _)| i)
        .collect();
    spanned_indices.sort_by_key(|&i| placed[i].row_span);

    for idx in spanned_indices {
        let pc = &placed[idx];
        let span_end = pc.start_row + pc.row_span;
        let current_h: f64 = row_heights[pc.start_row..span_end].iter().sum();
        if pc.req_h > current_h {
            let extra = (pc.req_h - current_h) / (pc.row_span as f64);
            for rh in &mut row_heights[pc.start_row..span_end] {
                *rh += extra;
            }
        }
    }

    let mut row_y = Vec::with_capacity(num_slice_rows + 1);
    let mut cur_y = origin_y;
    row_y.push(cur_y);
    for &rh in &row_heights {
        cur_y += rh;
        row_y.push(cur_y);
    }

    // Render each placed cell ONCE across its full spanned (x, y, w, h)
    for pc in placed {
        let cx = pc.x;
        let cw = pc.w;
        let cy = row_y[pc.start_row];
        let ch = row_y[pc.start_row + pc.row_span] - cy;
        let cell = pc.cell;
        let bf = doc_info.border_fill(cell.border_fill_id);
        // Honor explicit BorderFill background strictly (Hancom `is_header` is a repeat-row
        // semantic flag and never paints synthetic shading when `background_color` is None).
        if let Some(fill) = bf.background_color {
            ops.push((
                ReplayPlane::BehindText,
                PaintOp::FillRect {
                    x: cx,
                    y: cy,
                    width: cw,
                    height: ch,
                    color: fill,
                },
            ));
        }

        // Draw outer perimeter borders only (interior covered grid lines are suppressed)
        push_border(&mut ops, &bf.top, cx, cy, cx + cw, cy);
        push_border(&mut ops, &bf.bottom, cx, cy + ch, cx + cw, cy + ch);
        push_border(&mut ops, &bf.left, cx, cy, cx, cy + ch);
        push_border(&mut ops, &bf.right, cx + cw, cy, cx + cw, cy + ch);

        // Apply VerticalAlign inside cell
        let inner_h = (ch - pc.pad_t - pc.pad_b).max(0.0);
        let content_y = match cell.vertical_align {
            VerticalAlign::Top => cy + pc.pad_t,
            VerticalAlign::Center => cy + pc.pad_t + ((inner_h - pc.content_h) / 2.0).max(0.0),
            VerticalAlign::Bottom => cy + pc.pad_t + (inner_h - pc.content_h).max(0.0),
        };
        let cell_overflows = (pc.content_h + pc.pad_t + pc.pad_b > ch + 0.5)
            || ops_overflow_rect(&pc.ops, content_y, cx, cy, cw, ch);
        if cell_overflows {
            push_clipped_plane_ops(&mut ops, &pc.ops, cx, cy, cw, ch, content_y);
        } else {
            offset_plane_ops(&mut ops, &pc.ops, 0.0, content_y);
        }
    }

    let total_h = (row_y[num_slice_rows] - origin_y).max(1.0);
    LaidOutBlock {
        height_px: total_h,
        ops,
        footnotes: Vec::new(),
        reserved_zones: Vec::new(),
    }
}

/// Cell-level `RowBreak` splitter: splits a single oversized table row across multiple page fragments
/// at paragraph boundaries so tall cells (>1 page) never overflow or duplicate/drop content.
/// Each returned `LaidOutBlock` is laid out relative to `y = 0.0` (caller shifts to `cur_y`).
#[allow(clippy::too_many_arguments)]
pub fn layout_split_table_row_fragments(
    table: &Table,
    row_idx: usize,
    doc_info: &DocInfo,
    origin_x: f64,
    max_width_px: f64,
    first_avail_h: f64,
    full_page_h: f64,
    profile: RenderProfile,
) -> Vec<LaidOutBlock> {
    let Some(row) = table.rows.get(row_idx) else {
        return Vec::new();
    };
    let total_w = table.width.to_px().min(max_width_px).max(40.0);
    let cols = usize::from(table.col_count.max(1));
    let col_widths = compute_table_col_widths(table, cols, total_w);
    let mut col_x = Vec::with_capacity(cols + 1);
    let mut cur_x = origin_x;
    col_x.push(cur_x);
    for &w in &col_widths {
        cur_x += w;
        col_x.push(cur_x);
    }

    struct CellParaItem {
        y0: f64,
        y1: f64,
        ops: Vec<(ReplayPlane, PaintOp)>,
    }
    struct PreparedCell<'a> {
        cx: f64,
        cw: f64,
        pad_t: f64,
        pad_b: f64,
        cell: &'a crate::model::TableCell,
        paras: Vec<CellParaItem>,
        next_para: usize,
    }

    let mut prepared = Vec::new();
    let mut col_used = vec![false; cols];
    for cell in &row.cells {
        let sc = (cell.col as usize).min(cols - 1);
        if col_used[sc] {
            continue;
        }
        let span = (cell.col_span.max(1) as usize).min(cols - sc);
        for slot in col_used.iter_mut().skip(sc).take(span) {
            *slot = true;
        }
        let cx = col_x[sc];
        let cw = col_x[sc + span] - cx;
        let pad_l = resolve_cell_pad(cell.margin.left, 3.5);
        let pad_r = resolve_cell_pad(cell.margin.right, 3.5);
        let pad_t = resolve_cell_pad(cell.margin.top, 2.0);
        let pad_b = resolve_cell_pad(cell.margin.bottom, 2.0);
        let inner_w = (cw - pad_l - pad_r).max(12.0);

        let mut cy = 0.0;
        let mut paras = Vec::new();
        for p in &cell.paragraphs {
            let blk = layout_paragraph_for_profile(p, doc_info, cx + pad_l, 0.0, inner_w, profile);
            let h = blk.height_px;
            paras.push(CellParaItem {
                y0: cy,
                y1: cy + h,
                ops: blk.ops,
            });
            cy += h;
        }
        prepared.push(PreparedCell {
            cx,
            cw,
            pad_t,
            pad_b,
            cell,
            paras,
            next_para: 0,
        });
    }

    let mut fragments = Vec::new();
    let mut is_first = true;
    loop {
        let any_remaining = prepared.iter().any(|pc| pc.next_para < pc.paras.len());
        if !any_remaining && !fragments.is_empty() {
            break;
        }

        let budget = if is_first {
            first_avail_h.max(40.0)
        } else {
            full_page_h.max(40.0)
        };
        is_first = false;

        let mut frag_h = 1.0f64;
        let mut slice_ranges: Vec<(usize, usize)> = Vec::with_capacity(prepared.len());

        for pc in &mut prepared {
            let start = pc.next_para;
            let pad = pc.pad_t + pc.pad_b;
            let inner_budget = (budget - pad).max(16.0);
            let mut end = start;
            let mut acc_h = 0.0;
            while end < pc.paras.len() {
                let ph = pc.paras[end].y1 - pc.paras[end].y0;
                if end > start && acc_h + ph > inner_budget {
                    break;
                }
                acc_h += ph;
                end += 1;
            }
            pc.next_para = end;
            frag_h = frag_h.max(acc_h + pad);
            slice_ranges.push((start, end));
        }

        let mut ops = Vec::new();
        for (pc, (start, end)) in prepared.iter().zip(slice_ranges) {
            let bf = doc_info.border_fill(pc.cell.border_fill_id);
            if let Some(fill) = bf.background_color {
                ops.push((
                    ReplayPlane::BehindText,
                    PaintOp::FillRect {
                        x: pc.cx,
                        y: 0.0,
                        width: pc.cw,
                        height: frag_h,
                        color: fill,
                    },
                ));
            }
            push_border(&mut ops, &bf.top, pc.cx, 0.0, pc.cx + pc.cw, 0.0);
            push_border(&mut ops, &bf.bottom, pc.cx, frag_h, pc.cx + pc.cw, frag_h);
            push_border(&mut ops, &bf.left, pc.cx, 0.0, pc.cx, frag_h);
            push_border(
                &mut ops,
                &bf.right,
                pc.cx + pc.cw,
                0.0,
                pc.cx + pc.cw,
                frag_h,
            );

            let mut local_y = pc.pad_t;
            for item in &pc.paras[start..end] {
                offset_plane_ops(&mut ops, &item.ops, 0.0, local_y);
                local_y += item.y1 - item.y0;
            }
        }

        fragments.push(LaidOutBlock {
            height_px: frag_h,
            ops,
            footnotes: Vec::new(),
            reserved_zones: Vec::new(),
        });

        if !prepared.iter().any(|pc| pc.next_para < pc.paras.len()) {
            break;
        }
    }

    fragments
}

fn push_border(
    ops: &mut Vec<(ReplayPlane, PaintOp)>,
    edge: &BorderEdge,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) {
    if edge.kind == BorderLineKind::None {
        return;
    }
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-6 {
        return;
    }
    // Unit normal vector perpendicular to the border edge
    let nx = -dy / len;
    let ny = dx / len;
    // Preserve crisp Hancom 0.12mm (~0.45px) hairline borders without over-thickening to 0.75px
    let base_w = edge.width.to_px().clamp(0.45, 4.0);

    let emit_offset_line =
        |ops: &mut Vec<(ReplayPlane, PaintOp)>, offset: f64, width: f64, style: BorderLineKind| {
            ops.push((
                ReplayPlane::Body,
                PaintOp::StrokeLine {
                    x1: x1 + nx * offset,
                    y1: y1 + ny * offset,
                    x2: x2 + nx * offset,
                    y2: y2 + ny * offset,
                    width,
                    color: edge.color,
                    style,
                },
            ));
        };

    match edge.kind {
        BorderLineKind::DoubleSlim => {
            let thin = (base_w * 0.75).clamp(0.6, 1.5);
            let half_gap = ((thin + 1.2) * 0.5).max(0.95);
            emit_offset_line(ops, -half_gap, thin, BorderLineKind::Solid);
            emit_offset_line(ops, half_gap, thin, BorderLineKind::Solid);
        }
        BorderLineKind::SlimThick => {
            let thin = (base_w * 0.65).clamp(0.6, 1.4);
            let thick = (base_w * 1.6).clamp(1.6, 3.6);
            let half_gap = (thin + thick) * 0.25 + 0.6;
            emit_offset_line(ops, -half_gap, thin, BorderLineKind::Solid);
            emit_offset_line(ops, half_gap, thick, BorderLineKind::Solid);
        }
        BorderLineKind::ThickSlim => {
            let thin = (base_w * 0.65).clamp(0.6, 1.4);
            let thick = (base_w * 1.6).clamp(1.6, 3.6);
            let half_gap = (thin + thick) * 0.25 + 0.6;
            emit_offset_line(ops, -half_gap, thick, BorderLineKind::Solid);
            emit_offset_line(ops, half_gap, thin, BorderLineKind::Solid);
        }
        BorderLineKind::SlimThickSlim => {
            let thin = (base_w * 0.6).clamp(0.55, 1.2);
            let thick = (base_w * 1.45).clamp(1.5, 3.2);
            let step = (thin + thick) * 0.5 + 0.9;
            emit_offset_line(ops, -step, thin, BorderLineKind::Solid);
            emit_offset_line(ops, 0.0, thick, BorderLineKind::Solid);
            emit_offset_line(ops, step, thin, BorderLineKind::Solid);
        }
        other => {
            emit_offset_line(ops, 0.0, base_w, other);
        }
    }
}

/// Lay out and paginate a canonical [`crate::model::Document`] into a complete Paint IR v2
/// [`crate::paint::PaintDocument`] wiring `typeset`, `float_placement`, `table_layout`, `shapes`,
/// `equation`, `ooxml_chart`, `emf`, `ResourceArena`, `TextSourceTable`, `BookmarkNode` outline
/// trees, and URI/internal `LinkAnnotation`s across all 4 canonical `PaintPlane`s.
pub fn layout_document_to_paint_document(
    doc: &crate::model::Document,
    profile: RenderProfile,
) -> crate::paint::PaintDocument {
    crate::renderer::pagination::paginate_document_to_paint_document(doc, profile)
}

/// Lay out and paginate a lossless [`crate::model::DocumentLossless`] envelope into a complete
/// Paint IR v2 [`crate::paint::PaintDocument`] with full section furniture (`ColDef`, footnotes,
/// endnotes, even/odd headers & footers, master pages, page borders, watermarks, line numbers),
/// track changes, margin memos, hidden comments, `RichShapeObject`, `FormObject`, `RichTable`,
/// `ResourceArena`, `TextSourceTable`, bookmarks, and links.
pub fn layout_lossless_to_paint_document(
    lossless: &crate::model::DocumentLossless,
    profile: RenderProfile,
) -> crate::paint::PaintDocument {
    crate::renderer::pagination::paginate_lossless_to_paint_document(lossless, profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BorderFill, Run, TabDef, TabStop};
    use crate::units::HwpUnit;

    #[test]
    fn table_row_span_and_col_span_occupancy_grid_suppresses_interior_lines() {
        let mut doc_info = DocInfo::default();
        let mut table = Table::new_grid(1, 3, 2, HwpUnit::from_px(240.0));
        doc_info.border_fills.push(BorderFill::solid_box(
            10,
            Some(ColorRef::rgb(220, 235, 255)),
        ));
        if let Some(c00) = table.cell_mut(0, 0) {
            c00.row_span = 2;
            c00.border_fill_id = 10;
            c00.paragraphs = vec![Paragraph::from_text("Merged 2-row cell")];
        }
        if let Some(c10) = table.cell_mut(1, 0) {
            c10.paragraphs = vec![Paragraph::from_text("COVERED_SHOULD_NOT_DRAW")];
        }
        if let Some(c20) = table.cell_mut(2, 0) {
            c20.col_span = 2;
            c20.paragraphs = vec![Paragraph::from_text("Merged 2-col footer")];
        }
        if let Some(c21) = table.cell_mut(2, 1) {
            c21.paragraphs = vec![Paragraph::from_text("COVERED_COL_CELL")];
        }

        let blk = layout_table_rows(&table, &[0, 1, 2], &doc_info, 10.0, 20.0, 300.0);

        for (_, op) in &blk.ops {
            if let PaintOp::TextRun { text, .. } = op {
                assert!(!text.contains("COVERED_SHOULD_NOT_DRAW"));
                assert!(!text.contains("COVERED_COL_CELL"));
            }
        }

        let merged_fills: Vec<f64> = blk
            .ops
            .iter()
            .filter_map(|(_, op)| match op {
                PaintOp::FillRect { height, color, .. }
                    if *color == ColorRef::rgb(220, 235, 255) =>
                {
                    Some(*height)
                }
                _ => None,
            })
            .collect();
        assert_eq!(merged_fills.len(), 1);
        assert!(merged_fills[0] >= 44.0);

        let mid_y = 20.0 + merged_fills[0] / 2.0;
        let bad_interior_lines = blk.ops.iter().any(|(_, op)| match op {
            PaintOp::StrokeLine { x1, y1, x2, y2, .. } => {
                (y1 - y2).abs() < 0.5 && (*y1 - mid_y).abs() < 4.0 && *x1 < 60.0 && *x2 > 60.0
            }
            _ => false,
        });
        assert!(!bad_interior_lines);
    }

    #[test]
    fn table_row_span_straddle_cut_continues_cleanly_on_next_page_slice() {
        let mut doc_info = DocInfo::default();
        let merge_color = ColorRef::rgb(210, 240, 225);
        doc_info
            .border_fills
            .push(BorderFill::solid_box(11, Some(merge_color)));

        let mut table = Table::new_grid(5, 4, 2, HwpUnit::from_px(360.0));
        if let Some(c00) = table.cell_mut(0, 0) {
            c00.row_span = 4;
            c00.border_fill_id = 11;
            c00.paragraphs = vec![Paragraph::from_text("STRADDLE-ORIGIN")];
        }
        for r in 1..4 {
            if let Some(covered) = table.cell_mut(r, 0) {
                covered.paragraphs = vec![Paragraph::from_text(format!("COVERED-{r}"))];
            }
        }

        // Page 1 slice: logical rows [0, 1]
        let p1 = layout_table_rows(&table, &[0, 1], &doc_info, 0.0, 0.0, 400.0);
        // Page 2 slice: logical rows [2, 3]
        let p2 = layout_table_rows(&table, &[2, 3], &doc_info, 0.0, 0.0, 400.0);

        // Page 1 renders the origin text once and suppresses COVERED-1
        let p1_origin_count = p1
            .ops
            .iter()
            .filter(|(_, op)| matches!(op, PaintOp::TextRun { text, .. } if text.contains("STRADDLE-ORIGIN")))
            .count();
        assert_eq!(p1_origin_count, 1);

        // Page 2 reconstructs the straddling continuation box with matching fill,
        // suppresses COVERED-2 / COVERED-3, and does NOT duplicate STRADDLE-ORIGIN
        let p2_fill_h: Vec<f64> = p2
            .ops
            .iter()
            .filter_map(|(_, op)| match op {
                PaintOp::FillRect { height, color, .. } if *color == merge_color => Some(*height),
                _ => None,
            })
            .collect();
        assert_eq!(
            p2_fill_h.len(),
            1,
            "Page 2 must render one unified straddling continuation fill across rows 2..4"
        );
        assert!(p2_fill_h[0] >= 44.0);

        for (_, op) in &p2.ops {
            if let PaintOp::TextRun { text, .. } = op {
                assert!(!text.contains("COVERED-"));
                assert!(!text.contains("STRADDLE-ORIGIN"));
            }
        }
    }

    #[test]
    fn cell_level_row_break_splits_oversized_single_row_without_duplication() {
        let doc_info = DocInfo::default();
        let mut table = Table::new_grid(9, 1, 2, HwpUnit::from_px(360.0));
        let mut many_paras = Vec::new();
        for i in 0..20 {
            many_paras.push(Paragraph::from_text(format!("ROWBREAK-LINE-{i:02}")));
        }
        if let Some(c00) = table.cell_mut(0, 0) {
            c00.paragraphs = many_paras;
        }
        let frags = layout_split_table_row_fragments(
            &table,
            0,
            &doc_info,
            0.0,
            360.0,
            120.0,
            160.0,
            RenderProfile::Screen,
        );
        assert!(
            frags.len() >= 3,
            "20-paragraph row must split into >= 3 fragments, got {}",
            frags.len()
        );
        let mut seen: Vec<String> = Vec::new();
        for f in &frags {
            for (_, op) in &f.ops {
                if let PaintOp::TextRun { text, .. } = op
                    && text.starts_with("ROWBREAK-LINE-")
                {
                    seen.push(text.clone());
                }
            }
        }
        assert_eq!(
            seen.len(),
            20,
            "Every line must appear exactly once across fragments"
        );
    }

    #[test]
    fn table_vertical_align_positions_top_center_bottom() {
        let doc_info = DocInfo::default();
        let mut table = Table::new_grid(2, 1, 3, HwpUnit::from_px(300.0));
        for (col, valign) in [
            (0, VerticalAlign::Top),
            (1, VerticalAlign::Center),
            (2, VerticalAlign::Bottom),
        ] {
            if let Some(c) = table.cell_mut(0, col) {
                c.height = HwpUnit::from_px(100.0);
                c.vertical_align = valign;
                c.paragraphs = vec![Paragraph::from_text(format!("V{col}"))];
            }
        }
        let blk = layout_table_rows(&table, &[0], &doc_info, 0.0, 0.0, 300.0);
        let mut ys = [0.0f64; 3];
        for (_, op) in &blk.ops {
            if let PaintOp::TextRun { y, text, .. } = op {
                if text == "V0" {
                    ys[0] = *y;
                } else if text == "V1" {
                    ys[1] = *y;
                } else if text == "V2" {
                    ys[2] = *y;
                }
            }
        }
        assert!(ys[0] < ys[1] && ys[1] < ys[2]);
    }

    #[test]
    fn double_and_triple_borders_emit_parallel_stroke_lines() {
        let mut ops = Vec::new();
        let make_edge = |kind| BorderEdge {
            kind,
            width: HwpUnit::from_px(1.5),
            color: ColorRef::BLACK,
        };

        push_border(
            &mut ops,
            &make_edge(BorderLineKind::DoubleSlim),
            0.0,
            10.0,
            100.0,
            10.0,
        );
        assert_eq!(ops.len(), 2);

        ops.clear();
        push_border(
            &mut ops,
            &make_edge(BorderLineKind::SlimThick),
            0.0,
            10.0,
            100.0,
            10.0,
        );
        assert_eq!(ops.len(), 2);
        if let (PaintOp::StrokeLine { width: w1, .. }, PaintOp::StrokeLine { width: w2, .. }) =
            (&ops[0].1, &ops[1].1)
        {
            assert!(w1 < w2);
        }

        ops.clear();
        push_border(
            &mut ops,
            &make_edge(BorderLineKind::ThickSlim),
            0.0,
            10.0,
            100.0,
            10.0,
        );
        assert_eq!(ops.len(), 2);
        if let (PaintOp::StrokeLine { width: w1, .. }, PaintOp::StrokeLine { width: w2, .. }) =
            (&ops[0].1, &ops[1].1)
        {
            assert!(w1 > w2);
        }

        ops.clear();
        push_border(
            &mut ops,
            &make_edge(BorderLineKind::SlimThickSlim),
            0.0,
            10.0,
            100.0,
            10.0,
        );
        assert_eq!(ops.len(), 3);
    }

    #[test]
    fn kinsoku_and_word_boundary_line_breaking() {
        let doc_info = DocInfo::default();
        let para = Paragraph::from_text("가나다라. 마바(사아) typography 테스트「인용」입니다!");
        let blk = layout_paragraph_text(&para, &doc_info, 0.0, 0.0, 105.0);

        let lines: Vec<String> = blk
            .ops
            .iter()
            .filter_map(|(_, op)| match op {
                PaintOp::TextRun { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(lines.len() >= 3);

        for line in &lines {
            let trimmed = line.trim();
            if let Some(first) = trimmed.chars().next() {
                assert!(!is_kinsoku_no_line_start(first));
            }
            if let Some(last) = trimmed.chars().last() {
                assert!(!is_kinsoku_no_line_end(last));
            }
        }
        assert!(lines.iter().any(|l| l.contains("typography")));
    }

    #[test]
    fn exact_right_center_and_decimal_tab_alignment_and_leaders() {
        let mut doc_info = DocInfo::default();
        doc_info.tab_defs.push(TabDef {
            id: 5,
            auto_tab_left: false,
            auto_tab_right: false,
            stops: vec![
                TabStop {
                    position: HwpUnit::from_px(180.0),
                    align: TabAlign::Center,
                    leader: BorderLineKind::None,
                },
                TabStop {
                    position: HwpUnit::from_px(290.0),
                    align: TabAlign::Decimal,
                    leader: BorderLineKind::None,
                },
                TabStop {
                    position: HwpUnit::from_px(380.0),
                    align: TabAlign::Right,
                    leader: BorderLineKind::Dot,
                },
            ],
        });
        let ps_id = doc_info.push_para_shape(ParaShape {
            tab_def_id: 5,
            alignment: Alignment::Left,
            ..ParaShape::default()
        });

        let para = Paragraph {
            para_shape_id: ps_id,
            runs: vec![
                Run::text(0, "Item"),
                Run::control(0, InlineControl::Tab),
                Run::text(0, "MID"),
                Run::control(0, InlineControl::Tab),
                Run::text(0, "123.45"),
                Run::control(0, InlineControl::Tab),
                Run::text(0, "99"),
            ],
            ..Paragraph::default()
        };

        let blk = layout_paragraph_text(&para, &doc_info, 0.0, 0.0, 420.0);
        let cs0 = doc_info.char_shape(0);
        let fs0 = cs0.base_size.to_px().max(6.0);

        let mut mid_rect = None;
        let mut dec_rect = None;
        let mut right_rect = None;
        let mut has_dot_leader = false;
        for (_, op) in &blk.ops {
            match op {
                PaintOp::TextRun {
                    x, width_px, text, ..
                } => match text.as_str() {
                    "MID" => mid_rect = Some((*x, *width_px)),
                    "123.45" => dec_rect = Some((*x, *width_px)),
                    "99" => right_rect = Some((*x, *width_px)),
                    _ => {}
                },
                PaintOp::StrokeLine {
                    style: BorderLineKind::Dot,
                    ..
                } => has_dot_leader = true,
                _ => {}
            }
        }

        let (mx, mw) = mid_rect.expect("MID run");
        assert!(
            ((mx + mw * 0.5) - 180.0).abs() < 1.0,
            "Center tab must center MID at 180px, got {}",
            mx + mw * 0.5
        );

        let (dx, _) = dec_rect.expect("123.45 run");
        let prefix_123 = measure_text_px("123", fs0, &cs0);
        assert!(
            ((dx + prefix_123) - 290.0).abs() < 1.0,
            "Decimal tab must align '.' at 290px, got {}",
            dx + prefix_123
        );

        let (rx, rw) = right_rect.expect("99 run");
        assert!(
            ((rx + rw) - 380.0).abs() < 1.0,
            "Right tab must right-align '99' at explicit 380px (not clamped to 420px), got {}",
            rx + rw
        );
        assert!(has_dot_leader, "Dot tab leader must be emitted");
    }

    #[test]
    fn print_profile_suppresses_unmodified_clickhere_guide_but_keeps_filled_value() {
        let doc_info = DocInfo::default();
        let para = Paragraph {
            runs: vec![
                Run::text(0, "Name: "),
                Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::ClickHere,
                        name: "unmodified".to_string(),
                        command: "Clickhere:set:30:Direction:wstring:10:Enter Name ".to_string(),
                        instruction: "Enter Name".to_string(),
                        text: "Enter Name".to_string(),
                    }),
                ),
                Run::text(0, " / Author: "),
                Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::ClickHere,
                        name: "filled".to_string(),
                        command: "Author Guide;".to_string(),
                        instruction: "Author Guide".to_string(),
                        text: "Alice".to_string(),
                    }),
                ),
            ],
            ..Paragraph::default()
        };

        let screen_blk =
            layout_paragraph_for_profile(&para, &doc_info, 0.0, 0.0, 400.0, RenderProfile::Screen);
        let print_blk =
            layout_paragraph_for_profile(&para, &doc_info, 0.0, 0.0, 400.0, RenderProfile::Print);

        let screen_texts: Vec<&str> = screen_blk
            .ops
            .iter()
            .filter_map(|(_, op)| match op {
                PaintOp::TextRun { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let print_texts: Vec<&str> = print_blk
            .ops
            .iter()
            .filter_map(|(_, op)| match op {
                PaintOp::TextRun { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();

        assert!(screen_texts.iter().any(|t| t.contains("Enter Name")));
        assert!(screen_texts.iter().any(|t| t.contains("Alice")));
        assert!(
            !print_texts.iter().any(|t| t.contains("Enter Name")),
            "Print profile must suppress unmodified ClickHere guide: {print_texts:?}"
        );
        assert!(
            print_texts.iter().any(|t| t.contains("Alice")),
            "Print profile must preserve user-filled ClickHere value: {print_texts:?}"
        );
    }

    #[test]
    fn shape_reserved_square_wrap_narrows_adjacent_lines_and_expands_below() {
        let doc_info = DocInfo::default();
        let zone = ReservedZone {
            x_min: 0.0,
            x_max: 120.0,
            y_top: 0.0,
            y_bottom: 30.0,
            wrap_mode: TextWrapMode::Square,
            all_columns: false,
        };
        let para = Paragraph::from_text(
            "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen",
        );
        let blk = layout_paragraph_with_zones(
            &para,
            &doc_info,
            0.0,
            0.0,
            260.0,
            None,
            VerticalTextMode::Horizontal,
            RenderProfile::Screen,
            &[zone],
        );

        let text_xs: Vec<(f64, f64)> = blk
            .ops
            .iter()
            .filter_map(|(_, op)| match op {
                PaintOp::TextRun { x, y, .. } => Some((*x, *y)),
                _ => None,
            })
            .collect();
        assert!(text_xs.len() >= 3);
        // First line sits beside the Square zone (x >= 120.0)
        assert!(
            text_xs[0].0 >= 119.0,
            "Line overlapping Square zone must shift right to x>=120, got {:?}",
            text_xs[0]
        );
        // Later line below y_bottom=30 expands back to x=0
        assert!(
            text_xs.iter().any(|&(x, y)| y > 32.0 && x < 5.0),
            "Lines below Square zone must return to full column x=0: {text_xs:?}"
        );
    }

    #[test]
    fn superscript_subscript_and_shadow_text_effects() {
        let mut doc_info = DocInfo::default();
        let sup_id = doc_info.push_char_shape(CharShape {
            superscript: true,
            ..CharShape::default()
        });
        let sub_id = doc_info.push_char_shape(CharShape {
            subscript: true,
            ..CharShape::default()
        });
        let sh_id = doc_info.push_char_shape(CharShape {
            shadow: true,
            ..CharShape::default()
        });

        let para = Paragraph {
            para_shape_id: 0,
            runs: vec![
                Run::text(0, "X"),
                Run::text(sup_id, "2"),
                Run::text(sub_id, "i"),
                Run::text(sh_id, "S"),
            ],
            ..Paragraph::default()
        };

        let blk = layout_paragraph_text(&para, &doc_info, 0.0, 0.0, 300.0);
        let mut y_base = None;
        let mut y_sup = None;
        let mut y_sub = None;
        let mut s_runs = 0usize;
        for (_, op) in &blk.ops {
            if let PaintOp::TextRun { y, text, .. } = op {
                match text.as_str() {
                    "X" => y_base = Some(*y),
                    "2" => y_sup = Some(*y),
                    "i" => y_sub = Some(*y),
                    "S" => s_runs += 1,
                    _ => {}
                }
            }
        }
        assert!(y_sup.unwrap() < y_base.unwrap());
        assert!(y_sub.unwrap() > y_base.unwrap());
        assert_eq!(s_runs, 2);
    }

    #[test]
    fn vertical_rotate_latin_emits_90deg_rotated_latin_and_upright_cjk() {
        let doc_info = DocInfo::default();
        let para = Paragraph::from_text("한글 ABC 123 끝");

        let rot_blk = layout_paragraph_with_context(
            &para,
            &doc_info,
            0.0,
            0.0,
            200.0,
            None,
            VerticalTextMode::VerticalRotateLatin,
        );

        let mut rotated_runs = Vec::new();
        let mut upright_runs = Vec::new();
        for (_, op) in &rot_blk.ops {
            match op {
                PaintOp::RotatedTextRun {
                    text, angle_deg, ..
                } => rotated_runs.push((text.clone(), *angle_deg)),
                PaintOp::TextRun { text, .. } => upright_runs.push(text.clone()),
                _ => {}
            }
        }
        assert!(
            rotated_runs
                .iter()
                .any(|(t, a)| t == "ABC 123" && (*a - 90.0).abs() < 1e-6),
            "Latin run must emit 90-deg RotatedTextRun: {rotated_runs:?}"
        );
        assert!(upright_runs.iter().any(|t| t == "한"));
        assert!(upright_runs.iter().any(|t| t == "글"));
        assert!(upright_runs.iter().any(|t| t == "끝"));

        // VerticalUprightLatin keeps ASCII upright with zero RotatedTextRun ops
        let upright_blk = layout_paragraph_with_context(
            &para,
            &doc_info,
            0.0,
            0.0,
            200.0,
            None,
            VerticalTextMode::VerticalUprightLatin,
        );
        assert!(
            !upright_blk
                .ops
                .iter()
                .any(|(_, op)| matches!(op, PaintOp::RotatedTextRun { .. })),
            "VerticalUprightLatin must not emit RotatedTextRun"
        );
    }

    #[test]
    fn textbox_and_table_cell_emit_clip_rect_when_content_overflows() {
        use crate::model::TextBoxObject;

        let doc_info = DocInfo::default();
        // Fixed small TextBox (28px tall) containing 5 paragraphs -> must clip!
        let tb = TextBoxObject {
            width: HwpUnit::from_px(120.0),
            height: HwpUnit::from_px(28.0),
            border_fill_id: 1,
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: (0..5)
                .map(|i| Paragraph::from_text(format!("Overflow line {i}")))
                .collect(),
        };
        let para = Paragraph {
            runs: vec![Run::control(0, InlineControl::TextBox(Box::new(tb)))],
            ..Paragraph::default()
        };
        let tb_blk = layout_paragraph_text(&para, &doc_info, 0.0, 0.0, 300.0);
        let tb_pushes = tb_blk
            .ops
            .iter()
            .filter(|(_, op)| matches!(op, PaintOp::ClipRectPush { .. }))
            .count();
        let tb_pops = tb_blk
            .ops
            .iter()
            .filter(|(_, op)| matches!(op, PaintOp::ClipPop))
            .count();
        assert!(tb_pushes >= 1, "Overflowing TextBox must emit ClipRectPush");
        assert_eq!(
            tb_pushes, tb_pops,
            "ClipRectPush and ClipPop must be balanced"
        );

        // Narrow TableCell (40px wide) with an oversized embedded image -> must clip!
        let mut table = Table::new_grid(1, 1, 2, HwpUnit::from_px(80.0));
        if let Some(cell) = table.cell_mut(0, 0) {
            cell.paragraphs = vec![Paragraph {
                runs: vec![Run::control(
                    0,
                    InlineControl::Shape(Box::new(crate::model::ShapeObject {
                        kind: ShapeKind::Rectangle,
                        width: HwpUnit::from_px(120.0),
                        height: HwpUnit::from_px(80.0),
                        x_offset: HwpUnit::from_px(20.0),
                        y_offset: HwpUnit::ZERO,
                        stroke_color: ColorRef::BLACK,
                        fill_color: Some(ColorRef::rgb(200, 220, 240)),
                        stroke_width: HwpUnit::from_px(1.0),
                        points: Vec::new(),
                        treat_as_char: false,
                        wrap_mode: TextWrapMode::BehindText,
                        paragraphs: Vec::new(),
                    })),
                )],
                ..Paragraph::default()
            }];
        }
        let tbl_blk = layout_table_rows(&table, &[0], &doc_info, 0.0, 0.0, 80.0);
        let cell_pushes = tbl_blk
            .ops
            .iter()
            .filter(|(_, op)| matches!(op, PaintOp::ClipRectPush { .. }))
            .count();
        let cell_pops = tbl_blk
            .ops
            .iter()
            .filter(|(_, op)| matches!(op, PaintOp::ClipPop))
            .count();
        assert!(
            cell_pushes >= 1,
            "Overflowing TableCell must emit ClipRectPush"
        );
        assert_eq!(cell_pushes, cell_pops, "TableCell clips must be balanced");
    }

    #[test]
    fn baseline_uses_real_opentype_ascender_ratio() {
        let doc_info = DocInfo::default(); // font 0 = 함초롬바탕
        let fs = 16.0;
        let baseline = baseline_offset_for_font(&doc_info, 0, fs, false);
        let expected = FontEnvironment::default_system()
            .resolve("함초롬바탕", false)
            .metrics
            .baseline_offset_px(fs);
        assert!((baseline - expected).abs() < 1e-9);
        // Should be genuine OpenType ascender (~0.88 * fs = 14.08), NOT rough 0.95 * fs = 15.20
        assert!(
            (baseline - fs * 0.95).abs() > 0.2,
            "Baseline {baseline} should use true OpenType ascender ratio rather than rough 0.95 guess"
        );
    }

    #[test]
    fn header_cell_without_background_has_no_synthetic_fill_and_nested_table_renders() {
        let doc_info = DocInfo::default(); // border_fill 1 has background_color = None
        let mut outer = Table::new_grid(1, 1, 1, HwpUnit::from_px(300.0));
        let mut inner = Table::new_grid(2, 1, 1, HwpUnit::from_px(180.0));
        if let Some(ic) = inner.cell_mut(0, 0) {
            ic.border_fill_id = 1;
            ic.is_header = true;
            ic.paragraphs = vec![Paragraph::from_text("NESTED-CELL-TEXT")];
        }
        if let Some(oc) = outer.cell_mut(0, 0) {
            oc.border_fill_id = 1;
            oc.is_header = true;
            oc.paragraphs = vec![Paragraph {
                runs: vec![Run::control(0, InlineControl::Table(Box::new(inner)))],
                ..Paragraph::default()
            }];
        }

        let blk = layout_table_rows(&outer, &[0], &doc_info, 0.0, 0.0, 320.0);
        assert!(
            !blk.ops
                .iter()
                .any(|(_, op)| matches!(op, PaintOp::FillRect { .. })),
            "Header cells with background_color = None must not emit synthetic shading"
        );
        assert!(
            blk.ops.iter().any(
                |(_, op)| matches!(op, PaintOp::TextRun { text, .. } if text == "NESTED-CELL-TEXT")
            ),
            "Nested table inside a TableCell must render its text ops"
        );
    }

    #[test]
    fn wide_picture_clamps_to_available_width_preserving_aspect_ratio() {
        let mut doc_info = DocInfo::default();
        doc_info.bin_data.push(crate::model::BinDataItem {
            id: 1,
            name: "test.png".to_string(),
            ext: "png".to_string(),
            data: vec![0u8; 8],
        });
        let para = Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Picture(crate::model::PictureObject {
                    bin_item_id: 1,
                    width: HwpUnit::from_px(600.0),
                    height: HwpUnit::from_px(300.0),
                    treat_as_char: false,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: String::new(),
                }),
            )],
            ..Paragraph::default()
        };
        let blk = layout_paragraph_text(&para, &doc_info, 0.0, 0.0, 300.0);
        let img = blk.ops.iter().find_map(|(_, op)| match op {
            PaintOp::DrawImage { width, height, .. } => Some((*width, *height)),
            _ => None,
        });
        let (w, h) = img.expect("DrawImage op emitted");
        assert!((w - 300.0).abs() < 1e-6);
        assert!(
            (h - 150.0).abs() < 1e-6,
            "Expected aspect-preserving height 150.0, got {h}"
        );
    }

    #[test]
    fn paint_document_bridge_populates_all_planes_arena_text_sources_bookmarks_and_links() {
        use crate::model::{
            BinDataItem, BookmarkControl, BorderLineStyle, ChartKind, ChartObject, ChartSeries,
            CommonObjAttr, DiagonalShape, DiagonalSpec, Document, DocumentLossless,
            DrawingGeometry, EmfObject, EquationObject, FillBrush, FormControlKind, FormObject,
            GradientFill, GradientKind, HyperlinkControl, ParagraphExt, PictureObject,
            RichBorderEdge, RichBorderFill, RichInlineControl, RichShapeObject, RichTable,
            RichTableCell, ShapeComponentAttr, TableCell,
        };
        use crate::paint::{LinkTarget, LogicalPos, PaintPlane, PaintValidator};

        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs.clear();

        // Shared PNG bytes used twice -> ResourceArena must deduplicate to 1 ImageResource!
        let sample_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
        doc.doc_info.bin_data.push(BinDataItem {
            id: 1,
            name: "logo.png".to_string(),
            ext: "png".to_string(),
            data: sample_png.clone(),
        });
        doc.doc_info.bin_data.push(BinDataItem {
            id: 2,
            name: "logo_dup.png".to_string(),
            ext: "png".to_string(),
            data: sample_png,
        });
        // Real EMF payload
        let emf_bytes = emf::build_sample_emf();
        doc.doc_info.bin_data.push(BinDataItem {
            id: 3,
            name: "diagram.emf".to_string(),
            ext: "emf".to_string(),
            data: emf_bytes,
        });

        let h1_ps = doc.doc_info.push_para_shape(ParaShape {
            heading_kind: HeadingKind::Outline,
            heading_level: 0,
            ..Default::default()
        });
        let h2_ps = doc.doc_info.push_para_shape(ParaShape {
            heading_kind: HeadingKind::Outline,
            heading_level: 1,
            ..Default::default()
        });

        // Para 0: Top-level outline heading
        doc.sections[0]
            .paragraphs
            .push(Paragraph::styled_text(h1_ps, 0, "1. Architecture"));
        // Para 1: Child outline heading + bookmark destination
        doc.sections[0]
            .paragraphs
            .push(Paragraph::styled_text(h2_ps, 0, "1.1 Paint IR v2"));
        // Para 2: Body text + internal GoTo link + external URI link + 2 identical images + Equation + Chart + EMF
        let mut rich_para = Paragraph::from_text("Hit-testable body paragraph.");
        rich_para.runs.push(Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 1,
                width: HwpUnit::from_px(60.0),
                height: HwpUnit::from_px(40.0),
                treat_as_char: true,
                wrap_mode: TextWrapMode::TopAndBottom,
                alt_text: "logo1".to_string(),
            }),
        ));
        rich_para.runs.push(Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 2,
                width: HwpUnit::from_px(60.0),
                height: HwpUnit::from_px(40.0),
                treat_as_char: true,
                wrap_mode: TextWrapMode::TopAndBottom,
                alt_text: "logo2".to_string(),
            }),
        ));
        rich_para.runs.push(Run::control(
            0,
            InlineControl::Equation(EquationObject::new("a over b + sqrt{c}")),
        ));
        rich_para.runs.push(Run::control(
            0,
            InlineControl::Chart(Box::new(ChartObject {
                title: "Quarterly Sales".to_string(),
                kind: ChartKind::Column,
                categories: vec!["Q1".to_string(), "Q2".to_string()],
                series: vec![ChartSeries {
                    name: "2026".to_string(),
                    values: vec![10.0, 25.0],
                    color: Some(ColorRef::rgb(37, 99, 235)),
                }],
                width: HwpUnit::from_px(200.0),
                height: HwpUnit::from_px(120.0),
            })),
        ));
        rich_para.runs.push(Run::control(
            0,
            InlineControl::Emf(EmfObject {
                bin_item_id: 3,
                width: HwpUnit::from_px(100.0),
                height: HwpUnit::from_px(60.0),
            }),
        ));
        doc.sections[0].paragraphs.push(rich_para);

        // Para 3: RichTable with 18-style border, diagonal, gradient fill & FormObject + InFrontOfText float
        let mut lossless = DocumentLossless::from_document(doc);
        lossless
            .doc_info_ext
            .rich_border_fills
            .push(RichBorderFill {
                id: 20,
                left: RichBorderEdge {
                    style: BorderLineStyle::Wave,
                    width: HwpUnit::from_px(1.5),
                    color: ColorRef::rgb(15, 23, 42),
                },
                right: RichBorderEdge {
                    style: BorderLineStyle::Thick3D,
                    width: HwpUnit::from_px(2.0),
                    color: ColorRef::rgb(15, 23, 42),
                },
                top: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
                bottom: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
                slash_diagonal: DiagonalSpec {
                    shape: DiagonalShape::Slash,
                    crooked: false,
                    is_counter: false,
                },
                diagonal_edge: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
                fill: FillBrush::Gradient(GradientFill {
                    kind: GradientKind::Linear,
                    angle_deg: 45,
                    colors: vec![ColorRef::rgb(240, 249, 255), ColorRef::rgb(186, 230, 253)],
                    ..Default::default()
                }),
                ..Default::default()
            });

        let mut rt_cell =
            RichTableCell::from(TableCell::simple(0, 0, HwpUnit::from_px(200.0), "RichCell"));
        rt_cell.cell.border_fill_id = 20;
        let rich_table = RichTable {
            id: 99,
            common: CommonObjAttr::default(),
            row_count: 1,
            col_count: 1,
            cell_spacing: HwpUnit::ZERO,
            inner_margin: Default::default(),
            outer_margin: Default::default(),
            row_sizes: vec![1],
            border_fill_id: 20,
            break_mode: crate::model::CellBreakMode::CellBreak,
            repeat_header: true,
            zones: Vec::new(),
            caption: None,
            rows: vec![vec![rt_cell]],
            raw_table_attr: 0,
            raw_table_extra: Vec::new(),
        };

        let form_shape = RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_px(120.0),
                height: HwpUnit::from_px(28.0),
                text_wrap: TextWrapMode::InFrontOfText,
                treat_as_char: false,
                ..Default::default()
            },
            component: ShapeComponentAttr::default(),
            geometry: DrawingGeometry::Form(FormObject {
                kind: FormControlKind::Button,
                name: "SubmitBtn".to_string(),
                caption: "Submit".to_string(),
                ..Default::default()
            }),
        };

        lossless.paragraph_exts.insert(
            (0, 1),
            ParagraphExt {
                rich_controls: vec![RichInlineControl::Bookmark(BookmarkControl {
                    name: "sec_paint_ir".to_string(),
                })],
                ..Default::default()
            },
        );
        lossless.paragraph_exts.insert(
            (0, 2),
            ParagraphExt {
                rich_controls: vec![
                    RichInlineControl::Hyperlink(HyperlinkControl {
                        url: "#sec_paint_ir".to_string(),
                        target_type: "BOOKMARK".to_string(),
                        text: "Jump to Paint IR".to_string(),
                    }),
                    RichInlineControl::Hyperlink(HyperlinkControl {
                        url: "https://hwp2x.example.com".to_string(),
                        target_type: "URL".to_string(),
                        text: "External Site".to_string(),
                    }),
                    RichInlineControl::Shape(Box::new(form_shape)),
                    RichInlineControl::Table(Box::new(rich_table)),
                ],
                ..Default::default()
            },
        );

        let pdoc = layout_lossless_to_paint_document(&lossless, RenderProfile::Screen);

        // 1. Structural PaintValidator passes with ZERO errors!
        let report = PaintValidator::new().validate_document(&pdoc);
        assert!(
            report.is_valid(),
            "PaintDocument must validate cleanly: {:?}",
            report.issues
        );

        // 2. ResourceArena deduplicated the two identical PNG payloads into 1 image + registered gradient!
        let stats = pdoc.resources.stats();
        assert_eq!(
            stats.image_count, 1,
            "Identical BinData images must deduplicate"
        );
        assert!(
            stats.dedup_hits >= 1,
            "Second identical image must hit dedup cache"
        );
        assert!(
            stats.gradient_count >= 1,
            "RichTable gradient fill must register in ResourceArena"
        );

        // 3. Hierarchical BookmarkNode outline tree (`1. Architecture` -> child `1.1 Paint IR v2`)
        assert_eq!(pdoc.bookmarks.len(), 1);
        assert_eq!(pdoc.bookmarks[0].title, "1. Architecture");
        assert_eq!(pdoc.bookmarks[0].children.len(), 1);
        assert_eq!(pdoc.bookmarks[0].children[0].title, "1.1 Paint IR v2");

        // 4. Both internal `/GoTo` bookmark link and external URI link resolved properly!
        let links = &pdoc.pages[0].links;
        assert_eq!(links.len(), 2);
        assert!(
            links
                .iter()
                .any(|l| matches!(l.target, LinkTarget::InternalDest { page: 0, .. })),
            "Bookmark hyperlink must resolve to LinkTarget::InternalDest"
        );
        assert!(
            links.iter().any(
                |l| matches!(&l.target, LinkTarget::Uri(u) if u == "https://hwp2x.example.com")
            ),
            "External hyperlink must resolve to LinkTarget::Uri"
        );

        // 5. TextSourceTable maps logical (section=0, para=2, char=0) <-> visual bounding box & hit_test!
        let lookup = pdoc
            .text_sources
            .lookup_logical(LogicalPos::new(0, 2, 0))
            .expect("Para 2 text must be indexed in TextSourceTable");
        let hit = pdoc
            .text_sources
            .hit_test(0, lookup.x + 2.0, lookup.y + 2.0)
            .expect("Spatial hit_test must locate Para 2 text");
        assert!(hit.exact_hit);
        assert_eq!(hit.logical_pos.section_idx, 0);
        assert_eq!(hit.logical_pos.para_idx, 2);

        // 6. FloatOverlay plane contains the InFrontOfText FormObject!
        assert!(
            !pdoc.pages[0]
                .tree
                .plane(PaintPlane::FloatOverlay)
                .unwrap()
                .nodes
                .is_empty(),
            "InFrontOfText FormObject must route to PaintPlane::FloatOverlay"
        );

        // 7. Also verify convenience `layout_document_to_paint_document` on `Document::sample_demo()`!
        let demo = Document::sample_demo();
        let demo_pdoc = layout_document_to_paint_document(&demo, RenderProfile::Print);
        let demo_rep = PaintValidator::new().validate_document(&demo_pdoc);
        assert!(
            demo_rep.is_valid(),
            "sample_demo PaintDocument must validate cleanly: {:?}",
            demo_rep.issues
        );
        assert!(!demo_pdoc.text_sources.is_empty());
    }

    #[test]
    fn table_cell_zero_margin_and_compact_row_height_preserved() {
        use crate::model::{Document, TableCell, TableRow};
        use crate::units::{HwpUnit, Margins};

        let doc = Document::new_blank();
        let mut cell = TableCell::simple(0, 0, HwpUnit::from_px(200.0), "");
        cell.height = HwpUnit::from_px(5.0);
        cell.margin = Margins::uniform(HwpUnit::new(0));
        cell.paragraphs = vec![Paragraph::from_text("")];

        let mut tbl = Table::new_grid(1, 0, 1, HwpUnit::from_px(200.0));
        tbl.row_count = 1;
        tbl.rows.push(TableRow { cells: vec![cell] });

        let blk = layout_table_rows(&tbl, &[0], &doc.doc_info, 0.0, 0.0, 400.0);
        assert!(
            (blk.height_px - 5.0).abs() < 0.5,
            "5px decorative bar row must not be bloated to 22px, got {:.2}px",
            blk.height_px
        );

        // Verify explicit 0 left/top margin is not overwritten with default 3.5/2.0px padding.
        assert_eq!(resolve_cell_pad(HwpUnit::new(0), 3.5), 0.0);
        assert_eq!(resolve_cell_pad(HwpUnit::new(-1), 3.5), 3.5);
    }

    #[test]
    fn line_seg_governs_line_height_and_baseline() {
        use crate::model::Document;
        use crate::units::HwpUnit;

        let doc = Document::new_blank();
        let mut para = Paragraph::from_text("LineSeg fidelity");
        para.line_segs.push(crate::model::LineSeg {
            vpos: HwpUnit::from_px(0.0),
            line_height: HwpUnit::from_px(14.0),
            text_height: HwpUnit::from_px(13.0),
            baseline_distance: HwpUnit::from_px(11.0),
            line_spacing: HwpUnit::from_px(4.0),
            ..crate::model::LineSeg::default()
        });

        let blk = layout_paragraph_text(&para, &doc.doc_info, 0.0, 0.0, 400.0);
        assert!(
            (blk.height_px - 18.0).abs() < 0.5,
            "LineSeg line_height (14px) + line_spacing (4px) must yield 18px, got {:.2}px",
            blk.height_px
        );
        let text_y = blk.ops.iter().find_map(|(_, op)| match op {
            PaintOp::TextRun { y, .. } => Some(*y),
            _ => None,
        });
        assert!(
            text_y.is_some_and(|y| (y - 11.0).abs() < 0.5),
            "LineSeg baseline_distance (11px) must govern TextRun y, got {text_y:?}"
        );
    }
}
