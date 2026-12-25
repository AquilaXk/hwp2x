//! Print-ready **Form Flattening Engine** baking filled interactive Hancom [`FormObject`] controls
//! and `ClickHere` fields into static styled [`Paragraph`] / [`Run`] content so archival PDF,
//! HWPX, HTML, and SVG exports render identically everywhere.

use crate::document_core::forms::runtime::{
    FormFieldSource, FormFieldState, FormRuntime, FormValue,
};
use crate::model::{
    CheckState, Document, DocumentLossless, DrawingGeometry, FieldKind, FormControlKind,
    FormObject, InlineControl, Paragraph, RichFieldKind, RichInlineControl, RichShapeObject, Run,
    Section,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Configuration options controlling how interactive form controls are flattened into static runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlattenOptions {
    pub checked_box_glyph: String,
    pub unchecked_box_glyph: String,
    pub indeterminate_box_glyph: String,
    pub selected_radio_glyph: String,
    pub unselected_radio_glyph: String,
    pub password_mask_char: char,
    pub mask_passwords: bool,
    pub include_buttons: bool,
    pub include_scrollbars: bool,
    pub flatten_click_here: bool,
    pub suppress_empty_click_here: bool,
    pub empty_placeholder: String,
    pub list_separator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_char_shape_id: Option<u16>,
    /// When flattening a plain [`Document`], append static paragraphs for runtime [`FormObject`]
    /// controls that are not directly anchored inside `Document.sections`.
    pub append_unanchored_forms: bool,
}

impl Default for FlattenOptions {
    fn default() -> Self {
        Self {
            checked_box_glyph: "☑".to_string(),
            unchecked_box_glyph: "☐".to_string(),
            indeterminate_box_glyph: "☒".to_string(),
            selected_radio_glyph: "◉".to_string(),
            unselected_radio_glyph: "○".to_string(),
            password_mask_char: '•',
            mask_passwords: true,
            include_buttons: false,
            include_scrollbars: false,
            flatten_click_here: true,
            suppress_empty_click_here: true,
            empty_placeholder: String::new(),
            list_separator: ", ".to_string(),
            value_char_shape_id: None,
            append_unanchored_forms: true,
        }
    }
}

/// Telemetry summary returned by [`flatten_forms`] and [`flatten_lossless_forms`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FlattenReport {
    pub flattened_form_objects: usize,
    pub flattened_click_here: usize,
    pub removed_interactive_controls: usize,
    pub appended_paragraphs: usize,
    pub flattened_field_ids: Vec<String>,
}

/// Renders a single [`FormFieldState`] into its static print-ready string representation.
///
/// Returns `None` when a control should be omitted from print output (e.g. a `Button` or
/// `ScrollBar` when `include_buttons` / `include_scrollbars` is `false`).
pub fn format_runtime_field_text(field: &FormFieldState, opts: &FlattenOptions) -> Option<String> {
    match field.kind {
        FormControlKind::Button => opts.include_buttons.then(|| {
            let label = if !field.caption.trim().is_empty() {
                field.caption.trim()
            } else {
                field.id.as_str()
            };
            format!("[{label}]")
        }),
        FormControlKind::CheckBox => {
            let glyph = match field.value {
                FormValue::Check(CheckState::Checked) => &opts.checked_box_glyph,
                FormValue::Check(CheckState::Indeterminate) => &opts.indeterminate_box_glyph,
                _ => &opts.unchecked_box_glyph,
            };
            Some(join_glyph_and_label(glyph, &field.caption))
        }
        FormControlKind::RadioButton => {
            let glyph = if field.value == FormValue::Check(CheckState::Checked) {
                &opts.selected_radio_glyph
            } else {
                &opts.unselected_radio_glyph
            };
            let label = if !field.caption.trim().is_empty() {
                field.caption.as_str()
            } else {
                field.radio_export_value.as_str()
            };
            Some(join_glyph_and_label(glyph, label))
        }
        FormControlKind::ComboBox => {
            let text = field.value.as_text();
            if text.is_empty() {
                Some(opts.empty_placeholder.clone())
            } else {
                Some(text)
            }
        }
        FormControlKind::ListBox => {
            let selected = field.selected_items();
            if selected.is_empty() {
                Some(opts.empty_placeholder.clone())
            } else {
                Some(selected.join(&opts.list_separator))
            }
        }
        FormControlKind::Edit => {
            let raw = field.value.as_text();
            if raw.is_empty() {
                Some(opts.empty_placeholder.clone())
            } else if field.password && opts.mask_passwords {
                let count = raw.chars().count();
                Some(std::iter::repeat_n(opts.password_mask_char, count).collect())
            } else {
                Some(raw)
            }
        }
        FormControlKind::ScrollBar => opts.include_scrollbars.then(|| {
            let val = match field.value {
                FormValue::Scroll(v) => v,
                _ => field.scroll_min,
            };
            format!("{val} ({}..{})", field.scroll_min, field.scroll_max)
        }),
    }
}

/// Renders a standalone Hancom [`FormObject`] directly into its static print-ready text.
pub fn format_form_object_text(form: &FormObject, opts: &FlattenOptions) -> Option<String> {
    let temp = FormFieldState::from_form_object(form.name.clone(), form, 0, None);
    format_runtime_field_text(&temp, opts)
}

fn join_glyph_and_label(glyph: &str, label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        glyph.to_string()
    } else {
        format!("{glyph} {trimmed}")
    }
}

/// Print-ready **Form Flattening Engine** for [`Document`].
///
/// 1. Converts all `ClickHere` fields across sections, paragraphs, tables, text boxes, shapes,
///    headers, footers, and footnotes into static styled [`Run`]s using filled values from `runtime`.
/// 2. If `opts.append_unanchored_forms` is enabled, bakes any [`FormObject`]-backed controls in
///    `runtime` (checked `☑`/`☐`, radio `◉`/`○`, combo/list/edit values) cleanly into static
///    styled paragraphs/runs at their recorded `(section, paragraph)` anchor or at the end of the document.
pub fn flatten_forms(
    doc: &mut Document,
    runtime: &FormRuntime,
    opts: &FlattenOptions,
) -> FlattenReport {
    let mut report = FlattenReport::default();
    let mut handled_ids = BTreeSet::new();

    if opts.flatten_click_here {
        for sec in &mut doc.sections {
            for para in &mut sec.paragraphs {
                flatten_paragraph_click_here(para, runtime, opts, &mut report, &mut handled_ids);
            }
            for hf in sec.headers.iter_mut().chain(sec.footers.iter_mut()) {
                for para in &mut hf.paragraphs {
                    flatten_paragraph_click_here(
                        para,
                        runtime,
                        opts,
                        &mut report,
                        &mut handled_ids,
                    );
                }
            }
        }
    }

    if opts.append_unanchored_forms {
        bake_unanchored_runtime_forms(doc, runtime, opts, &mut report, &mut handled_ids);
    }

    report
}

/// Print-ready **Form Flattening Engine** for [`DocumentLossless`].
///
/// Replaces every interactive [`FormObject`] control embedded in `lossless.paragraph_exts`
/// (including controls nested inside [`ContainerShape`](crate::model::ContainerShape) groups)
/// and every `ClickHere` field with static styled [`Run`]s in `lossless.document`, removing the
/// interactive controls so archival PDF/HWPX exports render identically everywhere.
pub fn flatten_lossless_forms(
    lossless: &mut DocumentLossless,
    runtime: &FormRuntime,
    opts: &FlattenOptions,
) -> FlattenReport {
    let mut report = FlattenReport::default();
    let mut handled_ids = BTreeSet::new();

    // 1. Flatten all FormObject controls and RichFieldKind::ClickHere controls in paragraph_exts.
    let keys: Vec<(usize, usize)> = lossless.paragraph_exts.keys().copied().collect();
    for key in keys {
        let (sec_idx, para_idx) = key;
        let mut extracted_runs: Vec<(u16, String)> = Vec::new();

        if let Some(ext) = lossless.paragraph_exts.get_mut(&key) {
            let original = std::mem::take(&mut ext.rich_controls);
            let mut kept = Vec::with_capacity(original.len());

            for ctrl in original {
                match ctrl {
                    RichInlineControl::Shape(mut shape) => {
                        let remove_entire_shape = extract_and_flatten_shape_forms(
                            &mut shape,
                            runtime,
                            opts,
                            &mut extracted_runs,
                            &mut report,
                            &mut handled_ids,
                        );
                        if !remove_entire_shape {
                            kept.push(RichInlineControl::Shape(shape));
                        }
                    }
                    RichInlineControl::Field(rf)
                        if opts.flatten_click_here && rf.kind == RichFieldKind::ClickHere =>
                    {
                        report.removed_interactive_controls += 1;
                        if !rf.name.is_empty() && handled_ids.insert(rf.name.clone()) {
                            report.flattened_field_ids.push(rf.name);
                        }
                    }
                    other => kept.push(other),
                }
            }

            ext.rich_controls = kept;

            if opts.flatten_click_here {
                let before = ext.field_ranges.len();
                ext.field_ranges
                    .retain(|fr| fr.field.kind != RichFieldKind::ClickHere);
                report.removed_interactive_controls += before - ext.field_ranges.len();
            }
        }

        if !extracted_runs.is_empty() {
            append_runs_to_doc_location(
                &mut lossless.document,
                sec_idx,
                para_idx,
                extracted_runs,
                &mut report,
            );
        }
    }

    // 2. Flatten legacy ClickHere fields in lossless.document.
    if opts.flatten_click_here {
        for sec in &mut lossless.document.sections {
            for para in &mut sec.paragraphs {
                flatten_paragraph_click_here(para, runtime, opts, &mut report, &mut handled_ids);
            }
            for hf in sec.headers.iter_mut().chain(sec.footers.iter_mut()) {
                for para in &mut hf.paragraphs {
                    flatten_paragraph_click_here(
                        para,
                        runtime,
                        opts,
                        &mut report,
                        &mut handled_ids,
                    );
                }
            }
        }
    }

    // 3. Optionally bake any runtime-only FormObjects that were not anchored in paragraph_exts.
    if opts.append_unanchored_forms {
        bake_unanchored_runtime_forms(
            &mut lossless.document,
            runtime,
            opts,
            &mut report,
            &mut handled_ids,
        );
    }

    report
}

/// Recursively strips `DrawingGeometry::Form` controls from `shape` (including inside `Container`
/// groups), emitting flattened `(char_shape_id, text)` runs. Returns `true` if `shape` itself
/// should be removed from its parent list.
fn extract_and_flatten_shape_forms(
    shape: &mut RichShapeObject,
    runtime: &FormRuntime,
    opts: &FlattenOptions,
    out_runs: &mut Vec<(u16, String)>,
    report: &mut FlattenReport,
    handled_ids: &mut BTreeSet<String>,
) -> bool {
    match &mut shape.geometry {
        DrawingGeometry::Form(form) => {
            let field_name = form.name.trim().to_string();
            let live_field = (!field_name.is_empty())
                .then(|| runtime.field(&field_name))
                .flatten();

            let rendered = match live_field {
                Some(state) => format_runtime_field_text(state, opts),
                None => format_form_object_text(form, opts),
            };
            let cs = opts
                .value_char_shape_id
                .or_else(|| live_field.and_then(|f| f.char_shape_id))
                .or(form.char_shape_id)
                .unwrap_or(0);

            if let Some(text) = rendered
                && !text.is_empty()
            {
                out_runs.push((cs, text));
            }

            report.flattened_form_objects += 1;
            report.removed_interactive_controls += 1;
            if !field_name.is_empty() && handled_ids.insert(field_name.clone()) {
                report.flattened_field_ids.push(field_name);
            }
            true
        }
        DrawingGeometry::Container(container) => {
            let original = std::mem::take(&mut container.children);
            let mut kept = Vec::with_capacity(original.len());
            for mut child in original {
                let remove_child = extract_and_flatten_shape_forms(
                    &mut child,
                    runtime,
                    opts,
                    out_runs,
                    report,
                    handled_ids,
                );
                if !remove_child {
                    kept.push(child);
                }
            }
            container.children = kept;
            container.children.is_empty()
        }
        _ => false,
    }
}

fn flatten_paragraph_click_here(
    para: &mut Paragraph,
    runtime: &FormRuntime,
    opts: &FlattenOptions,
    report: &mut FlattenReport,
    handled_ids: &mut BTreeSet<String>,
) {
    let original_runs = std::mem::take(&mut para.runs);
    let mut new_runs = Vec::with_capacity(original_runs.len());

    for mut run in original_runs {
        match run.control.take() {
            Some(InlineControl::Field(field)) if field.kind == FieldKind::ClickHere => {
                let resolved = runtime
                    .get_text_value(&field.name)
                    .unwrap_or_else(|| field.text.clone());
                let cs = opts.value_char_shape_id.unwrap_or(run.char_shape_id);
                let final_text = if !resolved.is_empty() {
                    resolved
                } else if opts.suppress_empty_click_here {
                    opts.empty_placeholder.clone()
                } else {
                    field.instruction.clone()
                };

                if !final_text.is_empty() {
                    new_runs.push(Run::text(cs, final_text));
                }

                report.flattened_click_here += 1;
                report.removed_interactive_controls += 1;
                if !field.name.is_empty() && handled_ids.insert(field.name.clone()) {
                    report.flattened_field_ids.push(field.name);
                }
            }
            Some(InlineControl::Table(mut tbl)) => {
                for row in &mut tbl.rows {
                    for cell in &mut row.cells {
                        for p in &mut cell.paragraphs {
                            flatten_paragraph_click_here(p, runtime, opts, report, handled_ids);
                        }
                    }
                }
                run.control = Some(InlineControl::Table(tbl));
                new_runs.push(run);
            }
            Some(InlineControl::TextBox(mut tb)) => {
                for p in &mut tb.paragraphs {
                    flatten_paragraph_click_here(p, runtime, opts, report, handled_ids);
                }
                run.control = Some(InlineControl::TextBox(tb));
                new_runs.push(run);
            }
            Some(InlineControl::Shape(mut sh)) => {
                for p in &mut sh.paragraphs {
                    flatten_paragraph_click_here(p, runtime, opts, report, handled_ids);
                }
                run.control = Some(InlineControl::Shape(sh));
                new_runs.push(run);
            }
            Some(InlineControl::Footnote(mut fn_obj)) => {
                for p in &mut fn_obj.paragraphs {
                    flatten_paragraph_click_here(p, runtime, opts, report, handled_ids);
                }
                run.control = Some(InlineControl::Footnote(fn_obj));
                new_runs.push(run);
            }
            other => {
                run.control = other;
                new_runs.push(run);
            }
        }
    }

    para.runs = new_runs;
}

fn bake_unanchored_runtime_forms(
    doc: &mut Document,
    runtime: &FormRuntime,
    opts: &FlattenOptions,
    report: &mut FlattenReport,
    handled_ids: &mut BTreeSet<String>,
) {
    for id in runtime.field_ids_in_registration_order() {
        if handled_ids.contains(&id) {
            continue;
        }
        let Some(field) = runtime.field(&id) else {
            continue;
        };
        if field.source != FormFieldSource::FormObject {
            continue;
        }
        let Some(text) = format_runtime_field_text(field, opts) else {
            handled_ids.insert(id);
            continue;
        };
        let cs = opts
            .value_char_shape_id
            .or(field.char_shape_id)
            .unwrap_or(0);

        if !text.is_empty() {
            if let Some(loc) = field.location
                && doc
                    .sections
                    .get(loc.section)
                    .and_then(|s| s.paragraphs.get(loc.paragraph))
                    .is_some()
            {
                append_runs_to_doc_location(
                    doc,
                    loc.section,
                    loc.paragraph,
                    vec![(cs, text)],
                    report,
                );
            } else {
                if doc.sections.is_empty() {
                    doc.sections.push(Section::new(0));
                }
                if let Some(sec) = doc.sections.last_mut() {
                    sec.paragraphs.push(Paragraph::styled_text(0, cs, text));
                    report.appended_paragraphs += 1;
                }
            }
        }

        report.flattened_form_objects += 1;
        if handled_ids.insert(id.clone()) {
            report.flattened_field_ids.push(id);
        }
    }
}

fn append_runs_to_doc_location(
    doc: &mut Document,
    sec_idx: usize,
    para_idx: usize,
    runs: Vec<(u16, String)>,
    report: &mut FlattenReport,
) {
    if let Some(para) = doc
        .sections
        .get_mut(sec_idx)
        .and_then(|s| s.paragraphs.get_mut(para_idx))
    {
        for (cs, text) in runs {
            let needs_space = para.runs.last().is_some_and(|last| {
                !last.text.is_empty() && !last.text.ends_with(char::is_whitespace)
            });
            if needs_space {
                para.runs.push(Run::text(cs, format!(" {text}")));
            } else {
                para.runs.push(Run::text(cs, text));
            }
        }
    } else {
        if doc.sections.is_empty() {
            doc.sections.push(Section::new(0));
        }
        if let Some(sec) = doc.sections.last_mut() {
            let mut para = Paragraph::default();
            for (idx, (cs, text)) in runs.into_iter().enumerate() {
                if idx > 0 {
                    para.runs.push(Run::text(cs, format!(" {text}")));
                } else {
                    para.runs.push(Run::text(cs, text));
                }
            }
            sec.paragraphs.push(para);
            report.appended_paragraphs += 1;
        }
    }
}
