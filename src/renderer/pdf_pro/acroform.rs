//! Interactive PDF AcroForm Exporter (ISO 32000-1 §12.7).
//!
//! Converts all 7 Hancom [`FormObject`] controls (`Button`, `CheckBox`, `RadioButton`,
//! `ComboBox`, `ListBox`, `Edit`, `ScrollBar`) as well as `ClickHere` document fields into
//! spec-compliant PDF `/AcroForm` field dictionaries (`/FT /Btn`, `/FT /Tx`, `/FT /Ch`),
//! `/Subtype /Widget` annotations (`/Rect`, `/Ff`, `/V`, `/DV`, `/Opt`, `/MK`, `/DA`, `/AS`),
//! and deterministic Form XObject normal appearance streams (`/AP << /N ... >>`).

use crate::error::Result;
use crate::model::{
    CheckState, Document, DocumentLossless, DrawingGeometry, FieldKind, FormBackStyle,
    FormBorderType, FormControlKind, FormObject, InlineControl, RichInlineControl, RichShapeObject,
    ScrollBarOrientation,
};
use crate::renderer::fast_fmt::{write_f2, write_f3};
use crate::renderer::pdf_pro::pdfa_ua::emit_pdf_text_line;
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_literal, pdf_escape_name, pdf_text_string,
    zlib_compress,
};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

// ISO 32000-1 §12.7.3.1 / §12.7.4 Field Flags (`/Ff`, 1-based bit positions).
pub const FF_READ_ONLY: u32 = 1 << 0; // Bit 1
pub const FF_REQUIRED: u32 = 1 << 1; // Bit 2
pub const FF_MULTILINE: u32 = 1 << 12; // Bit 13 (Text)
pub const FF_PASSWORD: u32 = 1 << 13; // Bit 14 (Text)
pub const FF_NO_TOGGLE_TO_OFF: u32 = 1 << 14; // Bit 15 (Button/Radio)
pub const FF_RADIO: u32 = 1 << 15; // Bit 16 (Button/Radio)
pub const FF_PUSHBUTTON: u32 = 1 << 16; // Bit 17 (Button)
pub const FF_COMBO: u32 = 1 << 17; // Bit 18 (Choice)
pub const FF_EDIT: u32 = 1 << 18; // Bit 19 (Choice)
pub const FF_MULTI_SELECT: u32 = 1 << 21; // Bit 22 (Choice)

/// PDF AcroForm field type (`/FT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcroFieldType {
    /// `/FT /Btn` — PushButton, CheckBox, RadioButton.
    Btn,
    /// `/FT /Tx` — Text / Edit / Numeric ScrollBar field.
    Tx,
    /// `/FT /Ch` — ComboBox, ListBox.
    Ch,
}

impl AcroFieldType {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Btn => "Btn",
            Self::Tx => "Tx",
            Self::Ch => "Ch",
        }
    }
}

/// Explicit placement of a Hancom [`FormObject`] on a 0-based PDF page at `[x1, y1, x2, y2]` in points.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcroFormPlacement {
    pub page_index: usize,
    /// PDF user-space bounding box `[llx, lly, urx, ury]` in points (origin bottom-left).
    pub rect_pt: [f64; 4],
    pub form: FormObject,
}

/// Options controlling [`export_acroform_pdf`] and [`export_lossless_acroform_pdf`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcroFormOptions {
    /// Additional explicit [`FormObject`] placements to embed into the PDF.
    pub extra_forms: Vec<AcroFormPlacement>,
    /// Convert Hancom `ClickHere` inline fields in `Document` into interactive `/FT /Tx` fields.
    pub convert_click_here_fields: bool,
    /// Emit `/NeedAppearances true` in `/AcroForm` (default `false` because full `/AP << /N ... >>` streams are generated).
    pub need_appearances: bool,
    /// Default widget font size in points (default `10.0`).
    pub default_font_size: f64,
    /// Optional PDF `/Info /Title`.
    pub title: Option<String>,
    /// Compress appearance and content streams with FlateDecode (default `false`).
    pub compress_streams: bool,
}

impl Default for AcroFormOptions {
    fn default() -> Self {
        Self {
            extra_forms: Vec::new(),
            convert_click_here_fields: true,
            need_appearances: false,
            default_font_size: 10.0,
            title: None,
            compress_streams: false,
        }
    }
}

/// Normal appearance payload (`/AP << /N ... >>`): either a single stream or a named state map
/// (e.g. `Yes`/`Off` for CheckBox and `<export>`/`Off` for RadioButton).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppearanceNormal {
    Single(String),
    States(BTreeMap<String, String>),
}

/// Intermediate representation of a single interactive PDF AcroForm widget + field dictionary.
#[derive(Debug, Clone, PartialEq)]
pub struct AcroFormFieldSpec {
    pub source_kind: FormControlKind,
    pub field_type: AcroFieldType,
    pub name: String,
    pub tooltip: Option<String>,
    pub page_index: usize,
    pub rect_pt: [f64; 4],
    pub flags: u32,
    /// Raw PDF value syntax for `/V` (e.g. `/Yes`, `(hello)`, `[(A) (B)]`), or `None` for PushButton.
    pub value_pdf: Option<String>,
    /// Raw PDF value syntax for `/DV` (default value).
    pub default_value_pdf: Option<String>,
    /// Active appearance state name (`/AS`) for CheckBox / RadioButton.
    pub appearance_state: Option<String>,
    /// Choice options (`/Opt`) for ComboBox / ListBox.
    pub options: Vec<String>,
    /// Selected option indices (`/I`) for ListBox.
    pub selected_indices: Vec<usize>,
    /// Default appearance string (`/DA`), e.g. `"/Helv 10.00 Tf 0.000 0.000 0.000 rg"`.
    pub default_appearance: String,
    /// Appearance characteristics (`/MK`) caption (`/CA`).
    pub mk_caption: Option<String>,
    /// Appearance characteristics (`/MK`) background color (`/BG`).
    pub mk_bg: Option<ColorRef>,
    /// Appearance characteristics (`/MK`) border color (`/BC`).
    pub mk_bc: Option<ColorRef>,
    /// Deterministic normal appearance stream(s) (`/AP << /N ... >>`).
    pub normal_appearance: AppearanceNormal,
}

/// Convert any of the 7 Hancom [`FormObject`] variants into a complete [`AcroFormFieldSpec`]
/// including ISO 32000-1 `/FT`, `/Ff`, `/V`, `/DV`, `/Opt`, `/MK`, `/DA`, `/AS`, and deterministic
/// normal appearance stream(s).
pub fn build_acroform_field_spec(
    form: &FormObject,
    rect_pt: [f64; 4],
    page_index: usize,
    fallback_name: &str,
    default_font_size: f64,
) -> AcroFormFieldSpec {
    let name = if form.name.trim().is_empty() {
        fallback_name.to_string()
    } else {
        form.name.trim().to_string()
    };
    let w = (rect_pt[2] - rect_pt[0]).abs().max(12.0);
    let h = (rect_pt[3] - rect_pt[1]).abs().max(12.0);
    let font_size = default_font_size.clamp(6.0, (h * 0.65).max(6.0));

    let base_ro = if !form.enabled || form.read_only {
        FF_READ_ONLY
    } else {
        0
    };

    let bg = (form.back_style == FormBackStyle::Opaque).then_some(form.back_color);
    let bc = (form.draw_frame && form.border_type != FormBorderType::None)
        .then_some(ColorRef::rgb(100, 100, 100));

    let mut da = String::with_capacity(48);
    da.push_str("/Helv ");
    write_f2(&mut da, font_size);
    da.push_str(" Tf ");
    write_rgb_triplet(&mut da, form.fore_color);
    da.push_str(" rg");

    match form.kind {
        FormControlKind::Button => {
            let caption = if !form.caption.is_empty() {
                form.caption.clone()
            } else if !form.text.is_empty() {
                form.text.clone()
            } else {
                name.clone()
            };
            let btn_bg = bg.unwrap_or(ColorRef::rgb(236, 236, 236));
            let ap = build_button_ap(
                w,
                h,
                &caption,
                btn_bg,
                form.fore_color,
                form.border_type,
                font_size,
            );
            AcroFormFieldSpec {
                source_kind: FormControlKind::Button,
                field_type: AcroFieldType::Btn,
                name,
                tooltip: (!caption.is_empty()).then_some(caption.clone()),
                page_index,
                rect_pt,
                flags: base_ro | FF_PUSHBUTTON,
                value_pdf: None,
                default_value_pdf: None,
                appearance_state: None,
                options: Vec::new(),
                selected_indices: Vec::new(),
                default_appearance: da,
                mk_caption: Some(caption),
                mk_bg: Some(btn_bg),
                mk_bc: bc.or(Some(ColorRef::rgb(96, 96, 96))),
                normal_appearance: AppearanceNormal::Single(ap),
            }
        }
        FormControlKind::CheckBox => {
            let is_checked = form.check_state == CheckState::Checked;
            let state_name = if is_checked { "Yes" } else { "Off" };
            let mut states = BTreeMap::new();
            states.insert(
                "Yes".to_string(),
                build_checkbox_ap(w, h, true, bg, form.fore_color, &form.caption, font_size),
            );
            states.insert(
                "Off".to_string(),
                build_checkbox_ap(w, h, false, bg, form.fore_color, &form.caption, font_size),
            );
            AcroFormFieldSpec {
                source_kind: FormControlKind::CheckBox,
                field_type: AcroFieldType::Btn,
                name,
                tooltip: (!form.caption.is_empty()).then(|| form.caption.clone()),
                page_index,
                rect_pt,
                flags: base_ro,
                value_pdf: Some(format!("/{state_name}")),
                default_value_pdf: Some(format!("/{state_name}")),
                appearance_state: Some(state_name.to_string()),
                options: Vec::new(),
                selected_indices: Vec::new(),
                default_appearance: "/ZaDb 0 Tf 0 g".to_string(),
                mk_caption: Some("4".to_string()),
                mk_bg: bg,
                mk_bc: bc.or(Some(ColorRef::rgb(80, 80, 80))),
                normal_appearance: AppearanceNormal::States(states),
            }
        }
        FormControlKind::RadioButton => {
            let export_name = sanitize_export_state_name(if !form.value.trim().is_empty() {
                &form.value
            } else if !form.caption.trim().is_empty() {
                &form.caption
            } else {
                "Choice1"
            });
            let active = if form.check_state == CheckState::Checked {
                export_name.clone()
            } else {
                "Off".to_string()
            };
            let mut states = BTreeMap::new();
            states.insert(
                export_name.clone(),
                build_radio_ap(w, h, true, bg, form.fore_color, &form.caption, font_size),
            );
            states.insert(
                "Off".to_string(),
                build_radio_ap(w, h, false, bg, form.fore_color, &form.caption, font_size),
            );
            AcroFormFieldSpec {
                source_kind: FormControlKind::RadioButton,
                field_type: AcroFieldType::Btn,
                name,
                tooltip: (!form.caption.is_empty()).then(|| form.caption.clone()),
                page_index,
                rect_pt,
                flags: base_ro | FF_RADIO | FF_NO_TOGGLE_TO_OFF,
                value_pdf: Some(format!("/{}", pdf_escape_name(&active))),
                default_value_pdf: Some(format!("/{}", pdf_escape_name(&active))),
                appearance_state: Some(active),
                options: Vec::new(),
                selected_indices: Vec::new(),
                default_appearance: "/ZaDb 0 Tf 0 g".to_string(),
                mk_caption: Some("l".to_string()),
                mk_bg: bg,
                mk_bc: bc.or(Some(ColorRef::rgb(80, 80, 80))),
                normal_appearance: AppearanceNormal::States(states),
            }
        }
        FormControlKind::ComboBox => {
            let selected = form
                .selected_indices
                .first()
                .and_then(|&idx| form.items.get(idx))
                .cloned()
                .or_else(|| (!form.value.is_empty()).then(|| form.value.clone()))
                .or_else(|| (!form.text.is_empty()).then(|| form.text.clone()))
                .or_else(|| form.items.first().cloned())
                .unwrap_or_default();
            let val_pdf = pdf_text_string(&selected);
            let ap = build_combobox_ap(w, h, &selected, bg, form.fore_color, font_size);
            AcroFormFieldSpec {
                source_kind: FormControlKind::ComboBox,
                field_type: AcroFieldType::Ch,
                name,
                tooltip: (!form.caption.is_empty()).then(|| form.caption.clone()),
                page_index,
                rect_pt,
                flags: base_ro | FF_COMBO | FF_EDIT,
                value_pdf: Some(val_pdf.clone()),
                default_value_pdf: Some(val_pdf),
                appearance_state: None,
                options: form.items.clone(),
                selected_indices: form.selected_indices.clone(),
                default_appearance: da,
                mk_caption: None,
                mk_bg: bg,
                mk_bc: bc.or(Some(ColorRef::rgb(90, 90, 90))),
                normal_appearance: AppearanceNormal::Single(ap),
            }
        }
        FormControlKind::ListBox => {
            let multi = form.selected_indices.len() > 1;
            let flags = base_ro | if multi { FF_MULTI_SELECT } else { 0 };
            let val_pdf = if multi {
                let mut arr = String::from("[");
                for (i, &idx) in form.selected_indices.iter().enumerate() {
                    if let Some(item) = form.items.get(idx) {
                        if i > 0 {
                            arr.push(' ');
                        }
                        arr.push_str(&pdf_text_string(item));
                    }
                }
                arr.push(']');
                Some(arr)
            } else {
                let selected = form
                    .selected_indices
                    .first()
                    .and_then(|&idx| form.items.get(idx))
                    .cloned()
                    .or_else(|| (!form.value.is_empty()).then(|| form.value.clone()))
                    .or_else(|| form.items.first().cloned())
                    .unwrap_or_default();
                Some(pdf_text_string(&selected))
            };
            let ap = build_listbox_ap(
                w,
                h,
                &form.items,
                &form.selected_indices,
                bg,
                form.fore_color,
                font_size,
            );
            AcroFormFieldSpec {
                source_kind: FormControlKind::ListBox,
                field_type: AcroFieldType::Ch,
                name,
                tooltip: (!form.caption.is_empty()).then(|| form.caption.clone()),
                page_index,
                rect_pt,
                flags,
                value_pdf: val_pdf.clone(),
                default_value_pdf: val_pdf,
                appearance_state: None,
                options: form.items.clone(),
                selected_indices: form.selected_indices.clone(),
                default_appearance: da,
                mk_caption: None,
                mk_bg: bg,
                mk_bc: bc.or(Some(ColorRef::rgb(90, 90, 90))),
                normal_appearance: AppearanceNormal::Single(ap),
            }
        }
        FormControlKind::Edit => {
            let mut flags = base_ro;
            if form.multiline {
                flags |= FF_MULTILINE;
            }
            if form.password {
                flags |= FF_PASSWORD;
            }
            let text_val = if !form.text.is_empty() {
                form.text.clone()
            } else {
                form.value.clone()
            };
            let display_val = if form.password {
                "*".repeat(text_val.chars().count())
            } else {
                text_val.clone()
            };
            let val_pdf = pdf_text_string(&text_val);
            let ap = build_edit_ap(
                w,
                h,
                &display_val,
                form.multiline,
                bg,
                form.fore_color,
                font_size,
            );
            AcroFormFieldSpec {
                source_kind: FormControlKind::Edit,
                field_type: AcroFieldType::Tx,
                name,
                tooltip: (!form.caption.is_empty()).then(|| form.caption.clone()),
                page_index,
                rect_pt,
                flags,
                value_pdf: Some(val_pdf.clone()),
                default_value_pdf: Some(val_pdf),
                appearance_state: None,
                options: Vec::new(),
                selected_indices: Vec::new(),
                default_appearance: da,
                mk_caption: None,
                mk_bg: bg,
                mk_bc: bc.or(Some(ColorRef::rgb(90, 90, 90))),
                normal_appearance: AppearanceNormal::Single(ap),
            }
        }
        FormControlKind::ScrollBar => {
            let clamped = form.scroll_value.clamp(
                form.scroll_min.min(form.scroll_max),
                form.scroll_min.max(form.scroll_max),
            );
            let val_str = clamped.to_string();
            let val_pdf = pdf_text_string(&val_str);
            let orient_label = match form.scroll_orientation {
                ScrollBarOrientation::Vertical => "Vertical",
                ScrollBarOrientation::Horizontal => "Horizontal",
            };
            let tooltip = format!(
                "ScrollBar {orient_label} [{}..={}] step={}",
                form.scroll_min, form.scroll_max, form.scroll_page_step
            );
            let ap = build_scrollbar_ap(
                w,
                h,
                form.scroll_orientation,
                form.scroll_min,
                form.scroll_max,
                clamped,
                form.scroll_page_step,
                bg,
            );
            AcroFormFieldSpec {
                source_kind: FormControlKind::ScrollBar,
                field_type: AcroFieldType::Tx,
                name,
                tooltip: Some(tooltip),
                page_index,
                rect_pt,
                flags: base_ro,
                value_pdf: Some(val_pdf.clone()),
                default_value_pdf: Some(val_pdf),
                appearance_state: None,
                options: Vec::new(),
                selected_indices: Vec::new(),
                default_appearance: da,
                mk_caption: None,
                mk_bg: bg.or(Some(ColorRef::rgb(240, 240, 240))),
                mk_bc: bc.or(Some(ColorRef::rgb(120, 120, 120))),
                normal_appearance: AppearanceNormal::Single(ap),
            }
        }
    }
}

/// Export a clean-room [`Document`] with interactive PDF AcroForm fields (converting `ClickHere`
/// fields and any `options.extra_forms` [`FormObject`] placements).
pub fn export_acroform_pdf(doc: &Document, options: &AcroFormOptions) -> Result<Vec<u8>> {
    let page_def = doc.sections.first().map(|s| s.page_def).unwrap_or_default();
    let w = page_def.width.to_pt().max(144.0);
    let h = page_def.height.to_pt().max(144.0);
    let ml = page_def.margins.left.to_pt().clamp(18.0, w * 0.3);
    let mt = page_def.margins.top.to_pt().clamp(18.0, h * 0.3);

    let mut page_streams: Vec<String> = vec![String::with_capacity(1024)];
    let mut specs: Vec<AcroFormFieldSpec> = Vec::new();
    let mut cursor_y = h - mt;
    let mut auto_idx = 1usize;

    // Render basic paragraph text and collect interactive ClickHere fields
    for section in &doc.sections {
        for para in &section.paragraphs {
            let text = para.plain_text();
            if !text.trim().is_empty() {
                if cursor_y < 64.0 {
                    page_streams.push(String::with_capacity(1024));
                    cursor_y = h - mt;
                }
                let p_idx = page_streams.len() - 1;
                emit_pdf_text_line(
                    &mut page_streams[p_idx],
                    "Helv",
                    10.5,
                    ml,
                    cursor_y - 11.0,
                    text.trim(),
                );
                cursor_y -= 18.0;
            }
            if options.convert_click_here_fields {
                for run in &para.runs {
                    if let Some(InlineControl::Field(f)) = &run.control
                        && f.kind == FieldKind::ClickHere
                    {
                        if cursor_y < 64.0 {
                            page_streams.push(String::with_capacity(1024));
                            cursor_y = h - mt;
                        }
                        let p_idx = page_streams.len() - 1;
                        let rect = [ml, cursor_y - 20.0, (ml + 180.0).min(w - ml), cursor_y];
                        let form = FormObject {
                            kind: FormControlKind::Edit,
                            name: f.name.clone(),
                            caption: f.instruction.clone(),
                            text: f.text.clone(),
                            value: f.text.clone(),
                            ..FormObject::default()
                        };
                        specs.push(build_acroform_field_spec(
                            &form,
                            rect,
                            p_idx,
                            &format!("field_{auto_idx}"),
                            options.default_font_size,
                        ));
                        auto_idx += 1;
                        cursor_y -= 26.0;
                    }
                }
            }
        }
    }

    // Append explicit FormObject placements
    for placement in &options.extra_forms {
        while page_streams.len() <= placement.page_index {
            page_streams.push(String::new());
        }
        specs.push(build_acroform_field_spec(
            &placement.form,
            placement.rect_pt,
            placement.page_index,
            &format!("form_{auto_idx}"),
            options.default_font_size,
        ));
        auto_idx += 1;
    }

    let title = options
        .title
        .as_deref()
        .or((!doc.summary.title.is_empty()).then_some(doc.summary.title.as_str()))
        .unwrap_or("Interactive Form Document");

    assemble_acroform_pdf(&page_streams, (w, h), &mut specs, title, options)
}

/// Export a [`DocumentLossless`] directly, automatically extracting all embedded Hancom
/// [`FormObject`] controls from `paragraph_exts` (including nested `Container` shapes) into
/// interactive PDF AcroForm widgets!
pub fn export_lossless_acroform_pdf(
    doc: &DocumentLossless,
    options: &AcroFormOptions,
) -> Result<Vec<u8>> {
    let page_def = doc
        .document
        .sections
        .first()
        .map(|s| s.page_def)
        .unwrap_or_default();
    let w = page_def.width.to_pt().max(144.0);
    let h = page_def.height.to_pt().max(144.0);
    let ml = page_def.margins.left.to_pt().clamp(18.0, w * 0.3);
    let mt = page_def.margins.top.to_pt().clamp(18.0, h * 0.3);

    let mut extracted = options.extra_forms.clone();
    let mut cursor_y = h - mt - 24.0;
    let mut page_idx = 0usize;

    for ext in doc.paragraph_exts.values() {
        for ctrl in &ext.rich_controls {
            if let RichInlineControl::Shape(shape) = ctrl {
                collect_forms_from_shape(
                    shape,
                    w,
                    h,
                    ml,
                    mt,
                    &mut page_idx,
                    &mut cursor_y,
                    &mut extracted,
                );
            }
        }
    }

    let merged_opts = AcroFormOptions {
        extra_forms: extracted,
        ..options.clone()
    };
    export_acroform_pdf(&doc.document, &merged_opts)
}

/// Standalone exporter turning a slice of [`AcroFormPlacement`] widgets into an interactive AcroForm PDF.
pub fn export_forms_to_acroform_pdf(
    placements: &[AcroFormPlacement],
    page_size_pt: (f64, f64),
    options: &AcroFormOptions,
) -> Result<Vec<u8>> {
    let max_page = placements.iter().map(|p| p.page_index).max().unwrap_or(0);
    let page_streams = vec![String::new(); max_page + 1];
    let mut specs: Vec<AcroFormFieldSpec> = placements
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            build_acroform_field_spec(
                &p.form,
                p.rect_pt,
                p.page_index,
                &format!("form_{}", idx + 1),
                options.default_font_size,
            )
        })
        .collect();
    let title = options.title.as_deref().unwrap_or("AcroForm Document");
    assemble_acroform_pdf(&page_streams, page_size_pt, &mut specs, title, options)
}

#[allow(clippy::too_many_arguments)]
fn collect_forms_from_shape(
    shape: &RichShapeObject,
    page_w: f64,
    page_h: f64,
    ml: f64,
    mt: f64,
    page_idx: &mut usize,
    cursor_y: &mut f64,
    out: &mut Vec<AcroFormPlacement>,
) {
    match &shape.geometry {
        DrawingGeometry::Form(form) => {
            let fw = shape.common.width.to_pt();
            let fh = shape.common.height.to_pt();
            let fw = if fw > 8.0 {
                fw.min(page_w - ml * 2.0)
            } else {
                default_form_size(form.kind).0
            };
            let fh = if fh > 8.0 {
                fh.min(page_h * 0.5)
            } else {
                default_form_size(form.kind).1
            };
            if *cursor_y - fh < 48.0 {
                *page_idx += 1;
                *cursor_y = page_h - mt;
            }
            let x1 = ml + shape.common.horz_offset.to_pt().max(0.0);
            let x1 = x1.min((page_w - ml - fw).max(ml));
            let y2 = *cursor_y;
            let y1 = y2 - fh;
            *cursor_y = y1 - 10.0;
            out.push(AcroFormPlacement {
                page_index: *page_idx,
                rect_pt: [x1, y1, x1 + fw, y2],
                form: form.clone(),
            });
        }
        DrawingGeometry::Container(container) => {
            for child in &container.children {
                collect_forms_from_shape(child, page_w, page_h, ml, mt, page_idx, cursor_y, out);
            }
        }
        _ => {}
    }
}

fn default_form_size(kind: FormControlKind) -> (f64, f64) {
    match kind {
        FormControlKind::Button => (96.0, 24.0),
        FormControlKind::CheckBox | FormControlKind::RadioButton => (120.0, 18.0),
        FormControlKind::ComboBox => (144.0, 22.0),
        FormControlKind::ListBox => (144.0, 64.0),
        FormControlKind::Edit => (180.0, 22.0),
        FormControlKind::ScrollBar => (18.0, 96.0),
    }
}

fn assemble_acroform_pdf(
    page_streams: &[String],
    page_size_pt: (f64, f64),
    specs: &mut [AcroFormFieldSpec],
    title: &str,
    options: &AcroFormOptions,
) -> Result<Vec<u8>> {
    // Guarantee deterministic unique `/T` field names.
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for spec in specs.iter_mut() {
        let base = spec.name.clone();
        if !used_names.insert(spec.name.clone()) {
            let mut n = 2usize;
            loop {
                let candidate = format!("{base}_{n}");
                if used_names.insert(candidate.clone()) {
                    spec.name = candidate;
                    break;
                }
                n += 1;
            }
        }
    }

    let page_count = page_streams.len().max(1);
    let mut writer = PdfObjectWriter::with_capacity(16 + page_count * 3 + specs.len() * 3);

    let catalog_id = writer.reserve(); // 1
    let pages_id = writer.reserve(); // 2
    let helv_id = writer.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Name /Helv /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    let zadb_id = writer
        .alloc(b"<< /Type /Font /Subtype /Type1 /BaseFont /ZapfDingbats /Name /ZaDb >>".to_vec());
    let info_id = writer.alloc(
        format!(
            "<< /Title {} /Producer (hwp2x) /Creator (hwp2x) /CreationDate (D:20260101000000Z) /ModDate (D:20260101000000Z) >>",
            pdf_text_string(title)
        )
        .into_bytes(),
    );

    let page_ids: Vec<u32> = (0..page_count).map(|_| writer.reserve()).collect();
    let mut page_annots: Vec<Vec<u32>> = vec![Vec::new(); page_count];
    let mut all_field_ids: Vec<u32> = Vec::with_capacity(specs.len());

    // Emit Widget annotations + Normal Appearance Form XObjects
    for spec in specs.iter() {
        let p_idx = spec.page_index.min(page_count - 1);
        let page_ref = page_ids[p_idx];
        let w = (spec.rect_pt[2] - spec.rect_pt[0]).abs().max(12.0);
        let h = (spec.rect_pt[3] - spec.rect_pt[1]).abs().max(12.0);

        // Emit /AP << /N ... >>
        let ap_entry = match &spec.normal_appearance {
            AppearanceNormal::Single(stream_src) => {
                let ap_id = emit_form_xobject(
                    &mut writer,
                    w,
                    h,
                    stream_src,
                    helv_id,
                    zadb_id,
                    options.compress_streams,
                );
                format!("<< /N {ap_id} 0 R >>")
            }
            AppearanceNormal::States(state_map) => {
                let mut n_dict = String::from("<<");
                for (state_name, stream_src) in state_map {
                    let ap_id = emit_form_xobject(
                        &mut writer,
                        w,
                        h,
                        stream_src,
                        helv_id,
                        zadb_id,
                        options.compress_streams,
                    );
                    let _ = write!(n_dict, " /{} {ap_id} 0 R", pdf_escape_name(state_name));
                }
                n_dict.push_str(" >>");
                format!("<< /N {n_dict} >>")
            }
        };

        let mut dict = String::with_capacity(320);
        let _ = write!(
            dict,
            "<< /Type /Annot /Subtype /Widget /FT /{} /T {} /Rect [",
            spec.field_type.as_pdf_name(),
            pdf_text_string(&spec.name)
        );
        write_f2(&mut dict, spec.rect_pt[0]);
        dict.push(' ');
        write_f2(&mut dict, spec.rect_pt[1]);
        dict.push(' ');
        write_f2(&mut dict, spec.rect_pt[2]);
        dict.push(' ');
        write_f2(&mut dict, spec.rect_pt[3]);
        let _ = write!(dict, "] /P {page_ref} 0 R /F 4 /Ff {}", spec.flags);

        if let Some(ref tu) = spec.tooltip {
            let _ = write!(dict, " /TU {}", pdf_text_string(tu));
        }
        if let Some(ref v) = spec.value_pdf {
            let _ = write!(dict, " /V {v}");
        }
        if let Some(ref dv) = spec.default_value_pdf {
            let _ = write!(dict, " /DV {dv}");
        }
        if let Some(ref as_name) = spec.appearance_state {
            let _ = write!(dict, " /AS /{}", pdf_escape_name(as_name));
        }
        if !spec.options.is_empty() {
            dict.push_str(" /Opt [");
            for (i, opt) in spec.options.iter().enumerate() {
                if i > 0 {
                    dict.push(' ');
                }
                dict.push_str(&pdf_text_string(opt));
            }
            dict.push(']');
        }
        if !spec.selected_indices.is_empty() && spec.source_kind == FormControlKind::ListBox {
            dict.push_str(" /I [");
            for (i, idx) in spec.selected_indices.iter().enumerate() {
                if i > 0 {
                    dict.push(' ');
                }
                let _ = write!(dict, "{idx}");
            }
            dict.push(']');
        }
        let _ = write!(
            dict,
            " /DA {}",
            pdf_escape_literal(&spec.default_appearance)
        );

        // /MK Appearance Characteristics dictionary
        if spec.mk_caption.is_some() || spec.mk_bg.is_some() || spec.mk_bc.is_some() {
            dict.push_str(" /MK <<");
            if let Some(ref ca) = spec.mk_caption {
                let _ = write!(dict, " /CA {}", pdf_text_string(ca));
            }
            if let Some(bg) = spec.mk_bg {
                dict.push_str(" /BG [");
                write_rgb_triplet(&mut dict, bg);
                dict.push(']');
            }
            if let Some(bc) = spec.mk_bc {
                dict.push_str(" /BC [");
                write_rgb_triplet(&mut dict, bc);
                dict.push(']');
            }
            dict.push_str(" >>");
        }

        let _ = write!(dict, " /AP {ap_entry} >>");
        let widget_id = writer.alloc(dict.into_bytes());
        page_annots[p_idx].push(widget_id);
        all_field_ids.push(widget_id);
    }

    // Emit Page content streams & Page objects
    let (pw, ph) = page_size_pt;
    for p_idx in 0..page_count {
        let stream_str = page_streams.get(p_idx).map(String::as_str).unwrap_or("");
        let content_id = if options.compress_streams {
            let comp = zlib_compress(stream_str.as_bytes());
            let hdr = format!("<< /Filter /FlateDecode /Length {} >>", comp.len());
            writer.alloc(build_stream_object(&hdr, &comp))
        } else {
            let hdr = format!("<< /Length {} >>", stream_str.len());
            writer.alloc(build_stream_object(&hdr, stream_str.as_bytes()))
        };

        let mut pg = String::with_capacity(256);
        let _ = write!(pg, "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 ");
        write_f2(&mut pg, pw);
        pg.push(' ');
        write_f2(&mut pg, ph);
        let _ = write!(
            pg,
            "] /Resources << /Font << /Helv {helv_id} 0 R /ZaDb {zadb_id} 0 R >> >> /Contents {content_id} 0 R"
        );
        if !page_annots[p_idx].is_empty() {
            pg.push_str(" /Annots [");
            for (i, aid) in page_annots[p_idx].iter().enumerate() {
                if i > 0 {
                    pg.push(' ');
                }
                let _ = write!(pg, "{aid} 0 R");
            }
            pg.push(']');
        }
        pg.push_str(" >>");
        writer.set(page_ids[p_idx], pg.into_bytes());
    }

    // Emit /Pages
    let mut kids = String::new();
    for (i, pid) in page_ids.iter().enumerate() {
        if i > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{pid} 0 R");
    }
    writer.set(
        pages_id,
        format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes(),
    );

    // Emit /AcroForm dictionary
    let mut fields_str = String::new();
    for (i, fid) in all_field_ids.iter().enumerate() {
        if i > 0 {
            fields_str.push(' ');
        }
        let _ = write!(fields_str, "{fid} 0 R");
    }
    let need_ap = if options.need_appearances {
        "true"
    } else {
        "false"
    };
    let acroform_id = writer.alloc(
        format!(
            "<< /Fields [{fields_str}] /NeedAppearances {need_ap} /DR << /Font << /Helv {helv_id} 0 R /ZaDb {zadb_id} 0 R >> >> /DA (/Helv 10 Tf 0 g) >>"
        )
        .into_bytes(),
    );

    // Emit /Catalog
    writer.set(
        catalog_id,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R /AcroForm {acroform_id} 0 R >>")
            .into_bytes(),
    );

    let mut extra = BTreeMap::new();
    extra.insert("Info".to_string(), format!("{info_id} 0 R"));
    Ok(writer.finish("1.7", catalog_id, None, &extra, true))
}

fn emit_form_xobject(
    writer: &mut PdfObjectWriter,
    w: f64,
    h: f64,
    stream: &str,
    helv_id: u32,
    zadb_id: u32,
    compress: bool,
) -> u32 {
    let mut dict = String::with_capacity(192);
    dict.push_str("<< /Type /XObject /Subtype /Form /FormType 1 /BBox [0 0 ");
    write_f2(&mut dict, w);
    dict.push(' ');
    write_f2(&mut dict, h);
    let _ = write!(
        dict,
        "] /Resources << /Font << /Helv {helv_id} 0 R /ZaDb {zadb_id} 0 R >> >>"
    );
    if compress {
        let comp = zlib_compress(stream.as_bytes());
        let _ = write!(dict, " /Filter /FlateDecode /Length {} >>", comp.len());
        writer.alloc(build_stream_object(&dict, &comp))
    } else {
        let _ = write!(dict, " /Length {} >>", stream.len());
        writer.alloc(build_stream_object(&dict, stream.as_bytes()))
    }
}

// ============================================================================
// Deterministic Normal Appearance Stream Generators (All 7 FormControlKind)
// ============================================================================

fn build_button_ap(
    w: f64,
    h: f64,
    caption: &str,
    bg: ColorRef,
    fg: ColorRef,
    border: FormBorderType,
    font_size: f64,
) -> String {
    let mut s = String::with_capacity(256);
    s.push_str("q\n");
    write_rgb_triplet(&mut s, bg);
    s.push_str(" rg 0 0 ");
    write_f2(&mut s, w);
    s.push(' ');
    write_f2(&mut s, h);
    s.push_str(" re f\n");
    if border != FormBorderType::None {
        s.push_str("0.400 0.400 0.400 RG 1 w 0.5 0.5 ");
        write_f2(&mut s, (w - 1.0).max(1.0));
        s.push(' ');
        write_f2(&mut s, (h - 1.0).max(1.0));
        s.push_str(" re S\n");
    }
    if !caption.is_empty() {
        let approx_w = caption.chars().count() as f64 * font_size * 0.52;
        let tx = ((w - approx_w) * 0.5).max(3.0);
        let ty = ((h - font_size) * 0.5 + 1.5).max(2.0);
        write_ap_text(&mut s, "Helv", font_size, fg, tx, ty, caption);
    }
    s.push_str("Q\n");
    s
}

fn build_checkbox_ap(
    w: f64,
    h: f64,
    checked: bool,
    bg: Option<ColorRef>,
    fg: ColorRef,
    caption: &str,
    font_size: f64,
) -> String {
    let box_sz = h.min(w).clamp(8.0, 14.0);
    let by = ((h - box_sz) * 0.5).max(0.5);
    let mut s = String::with_capacity(256);
    s.push_str("q\n");
    if let Some(c) = bg {
        write_rgb_triplet(&mut s, c);
        s.push_str(" rg 0.5 ");
        write_f2(&mut s, by);
        s.push(' ');
        write_f2(&mut s, box_sz);
        s.push(' ');
        write_f2(&mut s, box_sz);
        s.push_str(" re f\n");
    }
    s.push_str("0.200 0.200 0.200 RG 1 w 0.5 ");
    write_f2(&mut s, by);
    s.push(' ');
    write_f2(&mut s, box_sz);
    s.push(' ');
    write_f2(&mut s, box_sz);
    s.push_str(" re S\n");
    if checked {
        // Crisp vector checkmark inside the box
        write_rgb_triplet(&mut s, fg);
        s.push_str(" RG 1.5 w 1 J ");
        write_f2(&mut s, 0.5 + box_sz * 0.20);
        s.push(' ');
        write_f2(&mut s, by + box_sz * 0.48);
        s.push_str(" m ");
        write_f2(&mut s, 0.5 + box_sz * 0.42);
        s.push(' ');
        write_f2(&mut s, by + box_sz * 0.22);
        s.push_str(" l ");
        write_f2(&mut s, 0.5 + box_sz * 0.82);
        s.push(' ');
        write_f2(&mut s, by + box_sz * 0.78);
        s.push_str(" l S\n");
    }
    if !caption.is_empty() && w > box_sz + 8.0 {
        let ty = ((h - font_size) * 0.5 + 1.5).max(2.0);
        write_ap_text(&mut s, "Helv", font_size, fg, box_sz + 4.5, ty, caption);
    }
    s.push_str("Q\n");
    s
}

fn build_radio_ap(
    w: f64,
    h: f64,
    selected: bool,
    bg: Option<ColorRef>,
    fg: ColorRef,
    caption: &str,
    font_size: f64,
) -> String {
    let r = (h.min(w).min(14.0) * 0.5).max(4.0);
    let cx = r + 1.0;
    let cy = h * 0.5;
    let mut s = String::with_capacity(320);
    s.push_str("q\n");
    if let Some(c) = bg {
        write_rgb_triplet(&mut s, c);
        s.push_str(" rg\n");
        append_circle_path(&mut s, cx, cy, r);
        s.push_str("f\n");
    }
    s.push_str("0.200 0.200 0.200 RG 1 w\n");
    append_circle_path(&mut s, cx, cy, r);
    s.push_str("S\n");
    if selected {
        write_rgb_triplet(&mut s, fg);
        s.push_str(" rg\n");
        append_circle_path(&mut s, cx, cy, r * 0.48);
        s.push_str("f\n");
    }
    if !caption.is_empty() && w > r * 2.0 + 8.0 {
        let ty = ((h - font_size) * 0.5 + 1.5).max(2.0);
        write_ap_text(&mut s, "Helv", font_size, fg, r * 2.0 + 5.0, ty, caption);
    }
    s.push_str("Q\n");
    s
}

fn build_combobox_ap(
    w: f64,
    h: f64,
    selected: &str,
    bg: Option<ColorRef>,
    fg: ColorRef,
    font_size: f64,
) -> String {
    let mut s = String::with_capacity(320);
    s.push_str("q\n");
    let fill = bg.unwrap_or(ColorRef::WHITE);
    write_rgb_triplet(&mut s, fill);
    s.push_str(" rg 0 0 ");
    write_f2(&mut s, w);
    s.push(' ');
    write_f2(&mut s, h);
    s.push_str(" re f\n");
    s.push_str("0.350 0.350 0.350 RG 0.8 w 0.4 0.4 ");
    write_f2(&mut s, (w - 0.8).max(1.0));
    s.push(' ');
    write_f2(&mut s, (h - 0.8).max(1.0));
    s.push_str(" re S\n");
    // Dropdown arrow button on right edge
    let btn_w = h.min(16.0).min(w * 0.3);
    let bx = w - btn_w;
    s.push_str("0.880 0.880 0.880 rg ");
    write_f2(&mut s, bx);
    s.push_str(" 0.8 ");
    write_f2(&mut s, (btn_w - 0.8).max(1.0));
    s.push(' ');
    write_f2(&mut s, (h - 1.6).max(1.0));
    s.push_str(" re f\n");
    // Downward triangle
    s.push_str("0.150 0.150 0.150 rg ");
    write_f2(&mut s, bx + btn_w * 0.25);
    s.push(' ');
    write_f2(&mut s, h * 0.62);
    s.push_str(" m ");
    write_f2(&mut s, bx + btn_w * 0.75);
    s.push(' ');
    write_f2(&mut s, h * 0.62);
    s.push_str(" l ");
    write_f2(&mut s, bx + btn_w * 0.50);
    s.push(' ');
    write_f2(&mut s, h * 0.35);
    s.push_str(" l f\n");
    if !selected.is_empty() {
        let ty = ((h - font_size) * 0.5 + 1.5).max(2.0);
        write_ap_text(&mut s, "Helv", font_size, fg, 3.0, ty, selected);
    }
    s.push_str("Q\n");
    s
}

fn build_listbox_ap(
    w: f64,
    h: f64,
    items: &[String],
    selected: &[usize],
    bg: Option<ColorRef>,
    fg: ColorRef,
    font_size: f64,
) -> String {
    let mut s = String::with_capacity(384);
    s.push_str("q\n");
    let fill = bg.unwrap_or(ColorRef::WHITE);
    write_rgb_triplet(&mut s, fill);
    s.push_str(" rg 0 0 ");
    write_f2(&mut s, w);
    s.push(' ');
    write_f2(&mut s, h);
    s.push_str(" re f\n");
    s.push_str("0.350 0.350 0.350 RG 0.8 w 0.4 0.4 ");
    write_f2(&mut s, (w - 0.8).max(1.0));
    s.push(' ');
    write_f2(&mut s, (h - 0.8).max(1.0));
    s.push_str(" re S\n");

    let row_h = (font_size * 1.35).max(11.0);
    let max_rows = ((h - 2.0) / row_h).floor().max(1.0) as usize;
    for (idx, item) in items.iter().take(max_rows).enumerate() {
        let ry = h - 1.5 - (idx as f64 + 1.0) * row_h;
        let is_sel = selected.contains(&idx);
        if is_sel {
            s.push_str("0.200 0.460 0.820 rg 1 ");
            write_f2(&mut s, ry.max(1.0));
            s.push(' ');
            write_f2(&mut s, (w - 2.0).max(1.0));
            s.push(' ');
            write_f2(&mut s, row_h);
            s.push_str(" re f\n");
        }
        let text_color = if is_sel { ColorRef::WHITE } else { fg };
        write_ap_text(&mut s, "Helv", font_size, text_color, 3.0, ry + 2.5, item);
    }
    s.push_str("Q\n");
    s
}

fn build_edit_ap(
    w: f64,
    h: f64,
    text: &str,
    multiline: bool,
    bg: Option<ColorRef>,
    fg: ColorRef,
    font_size: f64,
) -> String {
    let mut s = String::with_capacity(256);
    s.push_str("q\n");
    let fill = bg.unwrap_or(ColorRef::WHITE);
    write_rgb_triplet(&mut s, fill);
    s.push_str(" rg 0 0 ");
    write_f2(&mut s, w);
    s.push(' ');
    write_f2(&mut s, h);
    s.push_str(" re f\n");
    s.push_str("0.350 0.350 0.350 RG 0.8 w 0.4 0.4 ");
    write_f2(&mut s, (w - 0.8).max(1.0));
    s.push(' ');
    write_f2(&mut s, (h - 0.8).max(1.0));
    s.push_str(" re S\n");
    s.push_str("/Tx BMC\n");
    if multiline {
        let line_h = font_size * 1.3;
        let mut y = h - font_size - 2.0;
        for line in text.lines() {
            if y < 2.0 {
                break;
            }
            write_ap_text(&mut s, "Helv", font_size, fg, 3.0, y, line);
            y -= line_h;
        }
    } else if !text.is_empty() {
        let ty = ((h - font_size) * 0.5 + 1.5).max(2.0);
        write_ap_text(&mut s, "Helv", font_size, fg, 3.0, ty, text);
    }
    s.push_str("EMC\nQ\n");
    s
}

#[allow(clippy::too_many_arguments)]
fn build_scrollbar_ap(
    w: f64,
    h: f64,
    orientation: ScrollBarOrientation,
    min_v: i32,
    max_v: i32,
    val: i32,
    page_step: i32,
    bg: Option<ColorRef>,
) -> String {
    let mut s = String::with_capacity(384);
    s.push_str("q\n");
    let track = bg.unwrap_or(ColorRef::rgb(235, 235, 235));
    write_rgb_triplet(&mut s, track);
    s.push_str(" rg 0 0 ");
    write_f2(&mut s, w);
    s.push(' ');
    write_f2(&mut s, h);
    s.push_str(" re f\n");
    s.push_str("0.550 0.550 0.550 RG 0.6 w 0.3 0.3 ");
    write_f2(&mut s, (w - 0.6).max(1.0));
    s.push(' ');
    write_f2(&mut s, (h - 0.6).max(1.0));
    s.push_str(" re S\n");

    let span = (max_v - min_v).abs().max(1) as f64;
    let frac = ((val - min_v.min(max_v)) as f64 / span).clamp(0.0, 1.0);
    let step_ratio = (page_step.max(1) as f64 / (span + page_step.max(1) as f64)).clamp(0.15, 0.75);

    match orientation {
        ScrollBarOrientation::Vertical => {
            let cap = w.min(h * 0.25);
            let inner = (h - 2.0 * cap).max(4.0);
            let thumb_h = (inner * step_ratio).max(6.0).min(inner);
            let thumb_y = cap + (1.0 - frac) * (inner - thumb_h);
            // End caps
            s.push_str("0.820 0.820 0.820 rg 1 1 ");
            write_f2(&mut s, (w - 2.0).max(1.0));
            s.push(' ');
            write_f2(&mut s, (cap - 1.5).max(1.0));
            s.push_str(" re f\n");
            s.push_str("0.820 0.820 0.820 rg 1 ");
            write_f2(&mut s, h - cap + 0.5);
            s.push(' ');
            write_f2(&mut s, (w - 2.0).max(1.0));
            s.push(' ');
            write_f2(&mut s, (cap - 1.5).max(1.0));
            s.push_str(" re f\n");
            // Thumb
            s.push_str("0.620 0.620 0.620 rg 1.5 ");
            write_f2(&mut s, thumb_y);
            s.push(' ');
            write_f2(&mut s, (w - 3.0).max(1.0));
            s.push(' ');
            write_f2(&mut s, thumb_h);
            s.push_str(" re f\n");
        }
        ScrollBarOrientation::Horizontal => {
            let cap = h.min(w * 0.25);
            let inner = (w - 2.0 * cap).max(4.0);
            let thumb_w = (inner * step_ratio).max(6.0).min(inner);
            let thumb_x = cap + frac * (inner - thumb_w);
            // End caps
            s.push_str("0.820 0.820 0.820 rg 1 1 ");
            write_f2(&mut s, (cap - 1.5).max(1.0));
            s.push(' ');
            write_f2(&mut s, (h - 2.0).max(1.0));
            s.push_str(" re f\n");
            s.push_str("0.820 0.820 0.820 rg ");
            write_f2(&mut s, w - cap + 0.5);
            s.push_str(" 1 ");
            write_f2(&mut s, (cap - 1.5).max(1.0));
            s.push(' ');
            write_f2(&mut s, (h - 2.0).max(1.0));
            s.push_str(" re f\n");
            // Thumb
            s.push_str("0.620 0.620 0.620 rg ");
            write_f2(&mut s, thumb_x);
            s.push_str(" 1.5 ");
            write_f2(&mut s, thumb_w);
            s.push(' ');
            write_f2(&mut s, (h - 3.0).max(1.0));
            s.push_str(" re f\n");
        }
    }
    s.push_str("Q\n");
    s
}

/// Append a 4-segment cubic Bezier circle path (`kappa = 0.55228475`).
fn append_circle_path(out: &mut String, cx: f64, cy: f64, r: f64) {
    const KAPPA: f64 = 0.552_284_75;
    let k = r * KAPPA;
    write_f2(out, cx + r);
    out.push(' ');
    write_f2(out, cy);
    out.push_str(" m\n");
    // Q1: right -> top
    write_bezier(out, cx + r, cy + k, cx + k, cy + r, cx, cy + r);
    // Q2: top -> left
    write_bezier(out, cx - k, cy + r, cx - r, cy + k, cx - r, cy);
    // Q3: left -> bottom
    write_bezier(out, cx - r, cy - k, cx - k, cy - r, cx, cy - r);
    // Q4: bottom -> right
    write_bezier(out, cx + k, cy - r, cx + r, cy - k, cx + r, cy);
}

fn write_bezier(out: &mut String, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) {
    write_f2(out, x1);
    out.push(' ');
    write_f2(out, y1);
    out.push(' ');
    write_f2(out, x2);
    out.push(' ');
    write_f2(out, y2);
    out.push(' ');
    write_f2(out, x3);
    out.push(' ');
    write_f2(out, y3);
    out.push_str(" c\n");
}

fn write_ap_text(
    out: &mut String,
    font: &str,
    size: f64,
    color: ColorRef,
    x: f64,
    y: f64,
    text: &str,
) {
    let safe: String = text
        .chars()
        .map(|c| {
            if (0x20..=0x7E).contains(&(c as u32)) {
                c
            } else {
                '?'
            }
        })
        .collect();
    out.push_str("BT ");
    write_rgb_triplet(out, color);
    out.push_str(" rg /");
    out.push_str(font);
    out.push(' ');
    write_f2(out, size);
    out.push_str(" Tf ");
    write_f2(out, x);
    out.push(' ');
    write_f2(out, y);
    out.push_str(" Td ");
    out.push_str(&pdf_escape_literal(&safe));
    out.push_str(" Tj ET\n");
}

fn write_rgb_triplet(out: &mut String, c: ColorRef) {
    write_f3(out, f64::from(c.r) / 255.0);
    out.push(' ');
    write_f3(out, f64::from(c.g) / 255.0);
    out.push(' ');
    write_f3(out, f64::from(c.b) / 255.0);
}

fn sanitize_export_state_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("Off") {
        "Choice1".to_string()
    } else {
        cleaned
    }
}
