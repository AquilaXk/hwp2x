//! Backend-agnostic crisp vector renderer for all 7 classic Hancom interactive
//! `FormObject` controls (`PushButton`, `CheckBox`, `RadioButton`, `ComboBox`,
//! `ListBox`, `Edit`, `ScrollBar`).

use crate::model::shapes::{
    CheckState, FormBackStyle, FormBorderType, FormControlKind, FormObject, ScrollBarOrientation,
};
use crate::paint::{
    BorderLineStyle, ClipShape, FillRule, LayerNode, LineCap, LineJoin, PaintBrush, PaintColor,
    PaintCommand, SemanticRole, StrokeStyle, TextDecorations, VectorPath,
};
use crate::units::RectPx;

/// Typography resolved from either surrounding paragraph context (`follow_context == true`)
/// or an explicit `CharShapeID`.
#[derive(Debug, Clone)]
pub struct FormTypography {
    pub font_family: String,
    pub font_size_px: f64,
    pub bold: bool,
    pub italic: bool,
    pub dpi: f64,
}

impl Default for FormTypography {
    fn default() -> Self {
        Self {
            font_family: "'Noto Sans KR', 'Malgun Gothic', sans-serif".to_string(),
            font_size_px: 12.0,
            bold: false,
            italic: false,
            dpi: 96.0,
        }
    }
}

const FACE_BG: PaintColor = PaintColor::rgb(225, 225, 225);
const LIGHT_HIGHLIGHT: PaintColor = PaintColor::rgb(255, 255, 255);
const MID_LIGHT: PaintColor = PaintColor::rgb(227, 227, 227);
const MID_SHADOW: PaintColor = PaintColor::rgb(160, 160, 160);
const DARK_SHADOW: PaintColor = PaintColor::rgb(105, 105, 105);
const DISABLED_TEXT: PaintColor = PaintColor::rgb(130, 130, 130);
const SELECT_BG: PaintColor = PaintColor::rgb(0, 120, 215);
const TRACK_BG: PaintColor = PaintColor::rgb(240, 240, 240);

/// Render a [`FormObject`] into a semantic Paint IR v2 [`LayerNode`] and command stream.
pub fn render_form_object(
    form: &FormObject,
    bounds: RectPx,
    typo: &FormTypography,
) -> (LayerNode, Vec<PaintCommand>) {
    let cmds = render_form_to_commands(form, bounds, typo);
    let node = LayerNode::semantic_group(
        SemanticRole::FormControl,
        vec![LayerNode::leaf(cmds.clone())],
    );
    (node, cmds)
}

/// Render a [`FormObject`] directly into Paint IR v2 [`PaintCommand`]s within `bounds`.
pub fn render_form_to_commands(
    form: &FormObject,
    bounds: RectPx,
    typo: &FormTypography,
) -> Vec<PaintCommand> {
    if !bounds.width.is_finite()
        || !bounds.height.is_finite()
        || bounds.width <= 0.0
        || bounds.height <= 0.0
    {
        return Vec::new();
    }
    let scale = (typo.dpi / 96.0).clamp(0.5, 4.0);
    let text_color = if form.enabled {
        PaintColor::from(form.fore_color)
    } else {
        DISABLED_TEXT
    };
    let mut out = Vec::new();

    match form.kind {
        FormControlKind::Button => render_push_button(form, bounds, typo, text_color, &mut out),
        FormControlKind::CheckBox => {
            render_check_box(form, bounds, typo, scale, text_color, &mut out)
        }
        FormControlKind::RadioButton => {
            render_radio_button(form, bounds, typo, scale, text_color, &mut out)
        }
        FormControlKind::ComboBox => render_combo_box(form, bounds, typo, text_color, &mut out),
        FormControlKind::ListBox => render_list_box(form, bounds, typo, text_color, &mut out),
        FormControlKind::Edit => render_edit_box(form, bounds, typo, text_color, &mut out),
        FormControlKind::ScrollBar => render_scroll_bar(form, bounds, &mut out),
    }
    out
}

fn push_bevel_rect(out: &mut Vec<PaintCommand>, r: RectPx, raised: bool) {
    let (outer_tl, inner_tl, inner_br, outer_br) = if raised {
        (LIGHT_HIGHLIGHT, MID_LIGHT, MID_SHADOW, DARK_SHADOW)
    } else {
        (MID_SHADOW, DARK_SHADOW, MID_LIGHT, LIGHT_HIGHLIGHT)
    };
    let x0 = r.x;
    let y0 = r.y;
    let x1 = r.x + r.width;
    let y1 = r.y + r.height;
    let st = StrokeStyle::solid(1.0);

    // Outer 1px frame
    out.push(PaintCommand::StrokeLine {
        x1: x0,
        y1: y0 + 0.5,
        x2: x1,
        y2: y0 + 0.5,
        stroke: st.clone(),
        color: outer_tl,
        border_style: BorderLineStyle::Solid,
    });
    out.push(PaintCommand::StrokeLine {
        x1: x0 + 0.5,
        y1: y0,
        x2: x0 + 0.5,
        y2: y1,
        stroke: st.clone(),
        color: outer_tl,
        border_style: BorderLineStyle::Solid,
    });
    out.push(PaintCommand::StrokeLine {
        x1: x0,
        y1: y1 - 0.5,
        x2: x1,
        y2: y1 - 0.5,
        stroke: st.clone(),
        color: outer_br,
        border_style: BorderLineStyle::Solid,
    });
    out.push(PaintCommand::StrokeLine {
        x1: x1 - 0.5,
        y1: y0,
        x2: x1 - 0.5,
        y2: y1,
        stroke: st.clone(),
        color: outer_br,
        border_style: BorderLineStyle::Solid,
    });

    // Inner 1px bevel if box is large enough
    if r.width >= 5.0 && r.height >= 5.0 {
        out.push(PaintCommand::StrokeLine {
            x1: x0 + 1.0,
            y1: y0 + 1.5,
            x2: x1 - 1.0,
            y2: y0 + 1.5,
            stroke: st.clone(),
            color: inner_tl,
            border_style: BorderLineStyle::Solid,
        });
        out.push(PaintCommand::StrokeLine {
            x1: x0 + 1.5,
            y1: y0 + 1.0,
            x2: x0 + 1.5,
            y2: y1 - 1.0,
            stroke: st.clone(),
            color: inner_tl,
            border_style: BorderLineStyle::Solid,
        });
        out.push(PaintCommand::StrokeLine {
            x1: x0 + 1.0,
            y1: y1 - 1.5,
            x2: x1 - 1.0,
            y2: y1 - 1.5,
            stroke: st.clone(),
            color: inner_br,
            border_style: BorderLineStyle::Solid,
        });
        out.push(PaintCommand::StrokeLine {
            x1: x1 - 1.5,
            y1: y0 + 1.0,
            x2: x1 - 1.5,
            y2: y1 - 1.0,
            stroke: st,
            color: inner_br,
            border_style: BorderLineStyle::Solid,
        });
    }
}

fn push_control_frame(
    out: &mut Vec<PaintCommand>,
    form: &FormObject,
    r: RectPx,
    default_raised: bool,
) {
    if !form.draw_frame {
        return;
    }
    match form.border_type {
        FormBorderType::None => {}
        FormBorderType::Single => {
            out.push(PaintCommand::StrokeRect {
                rect: r,
                stroke: StrokeStyle::solid(1.0),
                color: DARK_SHADOW,
            });
        }
        FormBorderType::Raised => push_bevel_rect(out, r, true),
        FormBorderType::Sunken => push_bevel_rect(out, r, default_raised),
    }
}

fn push_label_text(
    out: &mut Vec<PaintCommand>,
    text: &str,
    x: f64,
    baseline_y: f64,
    width_px: f64,
    typo: &FormTypography,
    color: PaintColor,
) {
    if text.is_empty() {
        return;
    }
    out.push(PaintCommand::DrawText {
        x,
        y: baseline_y,
        text: text.to_string(),
        font_family: typo.font_family.clone(),
        font_resource_id: None,
        font_size_px: typo.font_size_px,
        bold: typo.bold,
        italic: typo.italic,
        color,
        width_px,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    });
}

fn estimate_label_width(text: &str, font_size_px: f64) -> f64 {
    text.chars()
        .map(|c| {
            if c.is_ascii() {
                font_size_px * 0.56
            } else {
                font_size_px * 0.98
            }
        })
        .sum()
}

fn render_push_button(
    form: &FormObject,
    r: RectPx,
    typo: &FormTypography,
    text_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    let face = if form.back_color == crate::units::ColorRef::WHITE {
        FACE_BG
    } else {
        PaintColor::from(form.back_color)
    };
    if form.back_style == FormBackStyle::Opaque {
        out.push(PaintCommand::FillRect {
            rect: r,
            brush: PaintBrush::Solid(face),
        });
    }
    // Classic PushButton uses 2px raised 3D bevel
    if form.draw_frame {
        match form.border_type {
            FormBorderType::None => {}
            FormBorderType::Single => out.push(PaintCommand::StrokeRect {
                rect: r,
                stroke: StrokeStyle::solid(1.0),
                color: DARK_SHADOW,
            }),
            FormBorderType::Raised | FormBorderType::Sunken => push_bevel_rect(out, r, true),
        }
    }
    let label = if !form.caption.is_empty() {
        &form.caption
    } else {
        &form.text
    };
    let text_w = estimate_label_width(label, typo.font_size_px);
    let tx = (r.x + (r.width - text_w) * 0.5).max(r.x + 3.0);
    let ty = r.y + (r.height + typo.font_size_px * 0.72) * 0.5;
    out.push(PaintCommand::PushClip {
        shape: ClipShape::Rect(r),
    });
    push_label_text(out, label, tx, ty, text_w, typo, text_color);
    out.push(PaintCommand::PopClip);
}

fn render_check_box(
    form: &FormObject,
    r: RectPx,
    typo: &FormTypography,
    scale: f64,
    text_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if form.back_style == FormBackStyle::Opaque {
        out.push(PaintCommand::FillRect {
            rect: r,
            brush: PaintBrush::Solid(PaintColor::from(form.back_color)),
        });
    }
    let box_sz = (13.0 * scale).min(r.height.max(8.0)).min(r.width.max(8.0));
    let bx = r.x + 2.0;
    let by = r.y + (r.height - box_sz) * 0.5;
    let check_rect = RectPx {
        x: bx,
        y: by,
        width: box_sz,
        height: box_sz,
    };

    // White interior (independent of outer `back_style`) + sunken 3D bevel
    out.push(PaintCommand::FillRect {
        rect: check_rect,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });
    push_bevel_rect(out, check_rect, false);

    match form.check_state {
        CheckState::Unchecked => {}
        CheckState::Checked => {
            let mut mark = VectorPath::with_capacity(3);
            mark.move_to(bx + box_sz * 0.22, by + box_sz * 0.52)
                .line_to(bx + box_sz * 0.44, by + box_sz * 0.74)
                .line_to(bx + box_sz * 0.80, by + box_sz * 0.28);
            out.push(PaintCommand::StrokePath {
                path: mark,
                stroke: StrokeStyle {
                    width: (1.7 * scale).clamp(1.2, 3.0),
                    dash_array: Vec::new(),
                    dash_offset: 0.0,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    miter_limit: 4.0,
                },
                color: text_color,
            });
        }
        CheckState::Indeterminate => {
            let inset = box_sz * 0.26;
            out.push(PaintCommand::FillRect {
                rect: RectPx {
                    x: bx + inset,
                    y: by + inset,
                    width: (box_sz - inset * 2.0).max(2.0),
                    height: (box_sz - inset * 2.0).max(2.0),
                },
                brush: PaintBrush::Solid(DARK_SHADOW),
            });
        }
    }

    let label = if !form.caption.is_empty() {
        &form.caption
    } else {
        &form.text
    };
    let lx = bx + box_sz + 5.0 * scale;
    let ly = r.y + (r.height + typo.font_size_px * 0.72) * 0.5;
    let avail = (r.x + r.width - lx).max(0.0);
    if avail > 2.0 && !label.is_empty() {
        out.push(PaintCommand::PushClip {
            shape: ClipShape::Rect(r),
        });
        push_label_text(
            out,
            label,
            lx,
            ly,
            estimate_label_width(label, typo.font_size_px),
            typo,
            text_color,
        );
        out.push(PaintCommand::PopClip);
    }
}

fn render_radio_button(
    form: &FormObject,
    r: RectPx,
    typo: &FormTypography,
    scale: f64,
    text_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if form.back_style == FormBackStyle::Opaque {
        out.push(PaintCommand::FillRect {
            rect: r,
            brush: PaintBrush::Solid(PaintColor::from(form.back_color)),
        });
    }
    let dia = (13.0 * scale).min(r.height.max(8.0)).min(r.width.max(8.0));
    let rad = dia * 0.5;
    let cx = r.x + 2.0 + rad;
    let cy = r.y + r.height * 0.5;

    // Sunken circular ring + crisp white interior
    out.push(PaintCommand::DrawEllipse {
        cx,
        cy,
        rx: rad,
        ry: rad,
        fill: Some(PaintBrush::Solid(PaintColor::WHITE)),
        stroke: Some((StrokeStyle::solid(1.2 * scale), DARK_SHADOW)),
    });
    if rad > 2.0 {
        out.push(PaintCommand::DrawEllipse {
            cx,
            cy,
            rx: rad - 1.0,
            ry: rad - 1.0,
            fill: None,
            stroke: Some((StrokeStyle::solid(0.8 * scale), MID_SHADOW)),
        });
    }
    if form.check_state == CheckState::Checked {
        let dot_r = (rad * 0.44).max(1.8);
        out.push(PaintCommand::DrawEllipse {
            cx,
            cy,
            rx: dot_r,
            ry: dot_r,
            fill: Some(PaintBrush::Solid(text_color)),
            stroke: None,
        });
    }

    let label = if !form.caption.is_empty() {
        &form.caption
    } else {
        &form.text
    };
    let lx = cx + rad + 5.0 * scale;
    let ly = r.y + (r.height + typo.font_size_px * 0.72) * 0.5;
    let avail = (r.x + r.width - lx).max(0.0);
    if avail > 2.0 && !label.is_empty() {
        out.push(PaintCommand::PushClip {
            shape: ClipShape::Rect(r),
        });
        push_label_text(
            out,
            label,
            lx,
            ly,
            estimate_label_width(label, typo.font_size_px),
            typo,
            text_color,
        );
        out.push(PaintCommand::PopClip);
    }
}

fn push_triangle_arrow(
    out: &mut Vec<PaintCommand>,
    cx: f64,
    cy: f64,
    size: f64,
    dir: (f64, f64),
    color: PaintColor,
) {
    let (dx, dy) = dir;
    let (nx, ny) = (-dy, dx);
    let tip = (cx + dx * size * 0.5, cy + dy * size * 0.5);
    let b1 = (
        cx - dx * size * 0.5 + nx * size * 0.65,
        cy - dy * size * 0.5 + ny * size * 0.65,
    );
    let b2 = (
        cx - dx * size * 0.5 - nx * size * 0.65,
        cy - dy * size * 0.5 - ny * size * 0.65,
    );
    let path = VectorPath::from_polygon(&[tip, b1, b2], true);
    out.push(PaintCommand::FillPath {
        path,
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::Solid(color),
    });
}

fn render_combo_box(
    form: &FormObject,
    r: RectPx,
    typo: &FormTypography,
    text_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if form.back_style == FormBackStyle::Opaque {
        out.push(PaintCommand::FillRect {
            rect: r,
            brush: PaintBrush::Solid(PaintColor::from(form.back_color)),
        });
    }
    push_control_frame(out, form, r, false);

    let btn_w = (r.height - 4.0).clamp(12.0, 20.0).min(r.width * 0.45);
    let btn_rect = RectPx {
        x: r.x + r.width - btn_w - 2.0,
        y: r.y + 2.0,
        width: btn_w,
        height: (r.height - 4.0).max(4.0),
    };
    out.push(PaintCommand::FillRect {
        rect: btn_rect,
        brush: PaintBrush::Solid(FACE_BG),
    });
    push_bevel_rect(out, btn_rect, true);
    push_triangle_arrow(
        out,
        btn_rect.x + btn_rect.width * 0.5,
        btn_rect.y + btn_rect.height * 0.52,
        (btn_w * 0.42).clamp(4.0, 7.0),
        (0.0, 1.0),
        text_color,
    );

    let selected_text = form
        .selected_indices
        .first()
        .and_then(|&idx| form.items.get(idx))
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| (!form.text.is_empty()).then_some(form.text.as_str()))
        .or_else(|| (!form.value.is_empty()).then_some(form.value.as_str()))
        .or_else(|| form.items.first().map(String::as_str))
        .unwrap_or("");

    let inner = RectPx {
        x: r.x + 3.0,
        y: r.y + 2.0,
        width: (r.width - btn_w - 7.0).max(0.0),
        height: (r.height - 4.0).max(0.0),
    };
    if inner.width > 2.0 && !selected_text.is_empty() {
        out.push(PaintCommand::PushClip {
            shape: ClipShape::Rect(inner),
        });
        let ty = inner.y + (inner.height + typo.font_size_px * 0.72) * 0.5;
        push_label_text(
            out,
            selected_text,
            inner.x + 2.0,
            ty,
            estimate_label_width(selected_text, typo.font_size_px),
            typo,
            text_color,
        );
        out.push(PaintCommand::PopClip);
    }
}

fn render_list_box(
    form: &FormObject,
    r: RectPx,
    typo: &FormTypography,
    text_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if form.back_style == FormBackStyle::Opaque {
        out.push(PaintCommand::FillRect {
            rect: r,
            brush: PaintBrush::Solid(PaintColor::from(form.back_color)),
        });
    }
    push_control_frame(out, form, r, false);

    let sb_w = 14.0f64.min(r.width * 0.35);
    let inner = RectPx {
        x: r.x + 2.0,
        y: r.y + 2.0,
        width: (r.width - sb_w - 4.0).max(0.0),
        height: (r.height - 4.0).max(0.0),
    };

    // Draw vertical scrollbar chrome on right edge
    if r.width >= 20.0 && r.height >= 16.0 {
        let sb_rect = RectPx {
            x: r.x + r.width - sb_w - 2.0,
            y: r.y + 2.0,
            width: sb_w,
            height: (r.height - 4.0).max(4.0),
        };
        let sb_dummy = FormObject {
            kind: FormControlKind::ScrollBar,
            scroll_orientation: ScrollBarOrientation::Vertical,
            scroll_min: 0,
            scroll_max: form.items.len().max(1) as i32,
            scroll_value: form.selected_indices.first().copied().unwrap_or(0) as i32,
            scroll_page_step: ((inner.height / (typo.font_size_px * 1.35)).floor() as i32).max(1),
            ..FormObject::default()
        };
        render_scroll_bar(&sb_dummy, sb_rect, out);
    }

    if inner.width <= 2.0 || inner.height <= 2.0 {
        return;
    }

    let row_h = (typo.font_size_px * 1.35).max(14.0);
    out.push(PaintCommand::PushClip {
        shape: ClipShape::Rect(inner),
    });
    for (idx, item) in form.items.iter().enumerate() {
        let row_y = inner.y + (idx as f64) * row_h;
        if row_y > inner.y + inner.height {
            break;
        }
        let selected = form.selected_indices.contains(&idx);
        if selected {
            out.push(PaintCommand::FillRect {
                rect: RectPx {
                    x: inner.x,
                    y: row_y,
                    width: inner.width,
                    height: row_h,
                },
                brush: PaintBrush::Solid(SELECT_BG),
            });
        }
        let fg = if selected {
            PaintColor::WHITE
        } else {
            text_color
        };
        let baseline = row_y + (row_h + typo.font_size_px * 0.72) * 0.5;
        push_label_text(
            out,
            item,
            inner.x + 3.0,
            baseline,
            estimate_label_width(item, typo.font_size_px),
            typo,
            fg,
        );
    }
    out.push(PaintCommand::PopClip);
}

fn render_edit_box(
    form: &FormObject,
    r: RectPx,
    typo: &FormTypography,
    text_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if form.back_style == FormBackStyle::Opaque {
        let bg = if form.read_only && form.back_color == crate::units::ColorRef::WHITE {
            TRACK_BG
        } else {
            PaintColor::from(form.back_color)
        };
        out.push(PaintCommand::FillRect {
            rect: r,
            brush: PaintBrush::Solid(bg),
        });
    }
    push_control_frame(out, form, r, false);

    let raw_text = if !form.text.is_empty() {
        &form.text
    } else {
        &form.value
    };
    if raw_text.is_empty() {
        return;
    }
    let display_text = if form.password {
        "•".repeat(raw_text.chars().count())
    } else {
        raw_text.to_string()
    };

    let inner = RectPx {
        x: r.x + 3.0,
        y: r.y + 2.0,
        width: (r.width - 6.0).max(0.0),
        height: (r.height - 4.0).max(0.0),
    };
    if inner.width <= 2.0 || inner.height <= 2.0 {
        return;
    }

    out.push(PaintCommand::PushClip {
        shape: ClipShape::Rect(inner),
    });
    if form.multiline {
        let line_h = (typo.font_size_px * 1.32).max(13.0);
        for (idx, line) in display_text.lines().enumerate() {
            let y = inner.y + (idx as f64) * line_h + typo.font_size_px * 0.95;
            if y - typo.font_size_px > inner.y + inner.height {
                break;
            }
            push_label_text(
                out,
                line,
                inner.x + 1.0,
                y,
                estimate_label_width(line, typo.font_size_px),
                typo,
                text_color,
            );
        }
    } else {
        let y = inner.y + (inner.height + typo.font_size_px * 0.72) * 0.5;
        push_label_text(
            out,
            &display_text,
            inner.x + 1.0,
            y,
            estimate_label_width(&display_text, typo.font_size_px),
            typo,
            text_color,
        );
    }
    out.push(PaintCommand::PopClip);
}

fn render_scroll_bar(form: &FormObject, r: RectPx, out: &mut Vec<PaintCommand>) {
    // Track trough
    out.push(PaintCommand::FillRect {
        rect: r,
        brush: PaintBrush::Solid(TRACK_BG),
    });
    out.push(PaintCommand::StrokeRect {
        rect: r,
        stroke: StrokeStyle::solid(0.8),
        color: MID_SHADOW,
    });

    let horizontal = form.scroll_orientation == ScrollBarOrientation::Horizontal
        || (form.scroll_orientation == ScrollBarOrientation::Vertical && r.width > r.height * 2.5);

    let range = (form.scroll_max - form.scroll_min).max(1) as f64;
    let page = (form.scroll_page_step.max(1) as f64).min(range);
    let ratio = ((form.scroll_value - form.scroll_min) as f64 / range).clamp(0.0, 1.0);
    let thumb_frac = (page / (range + page)).clamp(0.15, 0.85);

    if horizontal {
        let btn_w = r.height.min(r.width * 0.35).max(6.0);
        let left_btn = RectPx {
            x: r.x,
            y: r.y,
            width: btn_w,
            height: r.height,
        };
        let right_btn = RectPx {
            x: r.x + r.width - btn_w,
            y: r.y,
            width: btn_w,
            height: r.height,
        };
        out.push(PaintCommand::FillRect {
            rect: left_btn,
            brush: PaintBrush::Solid(FACE_BG),
        });
        push_bevel_rect(out, left_btn, true);
        push_triangle_arrow(
            out,
            left_btn.x + left_btn.width * 0.5,
            left_btn.y + left_btn.height * 0.5,
            (btn_w * 0.42).clamp(3.0, 6.5),
            (-1.0, 0.0),
            PaintColor::BLACK,
        );

        out.push(PaintCommand::FillRect {
            rect: right_btn,
            brush: PaintBrush::Solid(FACE_BG),
        });
        push_bevel_rect(out, right_btn, true);
        push_triangle_arrow(
            out,
            right_btn.x + right_btn.width * 0.5,
            right_btn.y + right_btn.height * 0.5,
            (btn_w * 0.42).clamp(3.0, 6.5),
            (1.0, 0.0),
            PaintColor::BLACK,
        );

        let track_len = (r.width - btn_w * 2.0).max(0.0);
        if track_len > 4.0 {
            let thumb_w = (track_len * thumb_frac).clamp(8.0, track_len);
            let thumb_x = r.x + btn_w + (track_len - thumb_w) * ratio;
            let thumb = RectPx {
                x: thumb_x,
                y: r.y + 1.0,
                width: thumb_w,
                height: (r.height - 2.0).max(2.0),
            };
            out.push(PaintCommand::FillRect {
                rect: thumb,
                brush: PaintBrush::Solid(FACE_BG),
            });
            push_bevel_rect(out, thumb, true);
        }
    } else {
        let btn_h = r.width.min(r.height * 0.35).max(6.0);
        let top_btn = RectPx {
            x: r.x,
            y: r.y,
            width: r.width,
            height: btn_h,
        };
        let bot_btn = RectPx {
            x: r.x,
            y: r.y + r.height - btn_h,
            width: r.width,
            height: btn_h,
        };
        out.push(PaintCommand::FillRect {
            rect: top_btn,
            brush: PaintBrush::Solid(FACE_BG),
        });
        push_bevel_rect(out, top_btn, true);
        push_triangle_arrow(
            out,
            top_btn.x + top_btn.width * 0.5,
            top_btn.y + top_btn.height * 0.5,
            (btn_h * 0.42).clamp(3.0, 6.5),
            (0.0, -1.0),
            PaintColor::BLACK,
        );

        out.push(PaintCommand::FillRect {
            rect: bot_btn,
            brush: PaintBrush::Solid(FACE_BG),
        });
        push_bevel_rect(out, bot_btn, true);
        push_triangle_arrow(
            out,
            bot_btn.x + bot_btn.width * 0.5,
            bot_btn.y + bot_btn.height * 0.5,
            (btn_h * 0.42).clamp(3.0, 6.5),
            (0.0, 1.0),
            PaintColor::BLACK,
        );

        let track_len = (r.height - btn_h * 2.0).max(0.0);
        if track_len > 4.0 {
            let thumb_h = (track_len * thumb_frac).clamp(8.0, track_len);
            let thumb_y = r.y + btn_h + (track_len - thumb_h) * ratio;
            let thumb = RectPx {
                x: r.x + 1.0,
                y: thumb_y,
                width: (r.width - 2.0).max(2.0),
                height: thumb_h,
            };
            out.push(PaintCommand::FillRect {
                rect: thumb,
                brush: PaintBrush::Solid(FACE_BG),
            });
            push_bevel_rect(out, thumb, true);
        }
    }
}
