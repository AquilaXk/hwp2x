//! Bidirectional JSON & XML/XFDF (ISO 19444) form-data import/export binding directly to
//! [`Document`], [`DocumentLossless`], and [`FormRuntime`] (`FormObject` controls + `ClickHere` fields).

use crate::document_core::forms::runtime::{FormRuntime, FormValue};
use crate::error::{Hwp2xError, Result};
use crate::model::{
    CheckState, Document, DocumentLossless, FieldKind, FormControlKind, InlineControl, Paragraph,
};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet};

/// Summary report returned by JSON and XFDF form-data import operations.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BindReport {
    pub updated_fields: Vec<String>,
    pub missing_fields: Vec<String>,
    pub skipped_readonly: Vec<String>,
    pub total_applied: usize,
}

// ── Runtime Data Extraction & Application ──────────────────────────────────

/// Extracts a deterministic JSON object representing all data-bearing fields in `runtime`.
///
/// - `Edit` & `ClickHere` -> JSON string
/// - `CheckBox` -> JSON bool (or `"indeterminate"` for tri-state)
/// - `RadioButton` with `group_name` -> grouped under `group_name` as selected export string (or `null`)
/// - `RadioButton` without `group_name` -> JSON bool
/// - `ComboBox` -> JSON string
/// - `ListBox` -> JSON array of selected item strings (multi-select) or JSON string (single-select)
/// - `ScrollBar` -> JSON integer
/// - `Button` -> omitted (action trigger, not a data field)
pub fn runtime_to_json_map(runtime: &FormRuntime) -> JsonMap<String, JsonValue> {
    let mut map = JsonMap::new();
    let mut emitted_groups = BTreeSet::new();

    for field in runtime.fields() {
        match field.kind {
            FormControlKind::Button => {}
            FormControlKind::Edit => {
                map.insert(field.id.clone(), JsonValue::String(field.value.as_text()));
            }
            FormControlKind::CheckBox => {
                let v = match field.value {
                    FormValue::Check(CheckState::Checked) => JsonValue::Bool(true),
                    FormValue::Check(CheckState::Unchecked) => JsonValue::Bool(false),
                    FormValue::Check(CheckState::Indeterminate) => {
                        JsonValue::String("indeterminate".to_string())
                    }
                    _ => JsonValue::Bool(field.value.as_bool()),
                };
                map.insert(field.id.clone(), v);
            }
            FormControlKind::RadioButton => {
                if let Some(group) = &field.group_name {
                    if emitted_groups.insert(group.clone()) {
                        let val = runtime
                            .radio_group_value(group)
                            .map(JsonValue::String)
                            .unwrap_or(JsonValue::Null);
                        map.insert(group.clone(), val);
                    }
                } else {
                    map.insert(field.id.clone(), JsonValue::Bool(field.value.as_bool()));
                }
            }
            FormControlKind::ComboBox => {
                map.insert(field.id.clone(), JsonValue::String(field.value.as_text()));
            }
            FormControlKind::ListBox => {
                let selected = field.selected_items();
                if field.multi_select || selected.len() > 1 {
                    map.insert(
                        field.id.clone(),
                        JsonValue::Array(selected.into_iter().map(JsonValue::String).collect()),
                    );
                } else {
                    map.insert(
                        field.id.clone(),
                        JsonValue::String(selected.into_iter().next().unwrap_or_default()),
                    );
                }
            }
            FormControlKind::ScrollBar => {
                let num = match field.value {
                    FormValue::Scroll(v) => v,
                    _ => field.scroll_min,
                };
                map.insert(field.id.clone(), JsonValue::from(num));
            }
        }
    }

    map
}

/// Applies a JSON object map onto `runtime`, enforcing radio-group mutual exclusion,
/// scrollbar clamping, and read-only guards.
pub fn apply_json_map_to_runtime(
    runtime: &mut FormRuntime,
    map: &JsonMap<String, JsonValue>,
) -> BindReport {
    let mut report = BindReport::default();

    for (key, val) in map {
        if let Some(field) = runtime.field(key) {
            if field.read_only || !field.enabled {
                report.skipped_readonly.push(key.clone());
                continue;
            }
            let kind = field.kind;
            let items = field.items.clone();
            let applied = match kind {
                FormControlKind::Button => false,
                FormControlKind::CheckBox | FormControlKind::RadioButton => {
                    let st = json_to_check_state(val);
                    runtime.set_checked(key, st).is_ok()
                }
                FormControlKind::ScrollBar => {
                    if let Some(n) = json_to_i32(val) {
                        runtime.set_scroll(key, n).is_ok()
                    } else {
                        false
                    }
                }
                FormControlKind::ListBox => {
                    let wanted = json_to_string_list(val);
                    let indices: Vec<usize> = wanted
                        .iter()
                        .filter_map(|w| items.iter().position(|it| it == w))
                        .collect();
                    runtime.select_list_indices(key, indices).is_ok()
                }
                FormControlKind::ComboBox => {
                    let text = json_to_scalar_string(val);
                    runtime.set_combo_text(key, text).is_ok()
                }
                FormControlKind::Edit => {
                    let text = json_to_scalar_string(val);
                    runtime.set_text(key, text).is_ok()
                }
            };
            if applied {
                report.updated_fields.push(key.clone());
                report.total_applied += 1;
            }
            continue;
        }

        // Check if `key` names a RadioButton `group_name`.
        let members = runtime.radio_group_members(key);
        if !members.is_empty() {
            if val.is_null() {
                let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
                let mut any_changed = false;
                for id in ids {
                    if runtime.set_checked(&id, CheckState::Unchecked).is_ok() {
                        any_changed = true;
                    }
                }
                if any_changed {
                    report.updated_fields.push(key.clone());
                    report.total_applied += 1;
                }
            } else {
                let target_val = json_to_scalar_string(val);
                if runtime.select_radio_by_value(key, &target_val).is_ok() {
                    report.updated_fields.push(key.clone());
                    report.total_applied += 1;
                } else {
                    report.missing_fields.push(key.clone());
                }
            }
            continue;
        }

        report.missing_fields.push(key.clone());
    }

    report
}

// ── Public JSON Export / Import API ────────────────────────────────────────

/// Exports all form fields currently tracked in `runtime` as pretty-printed JSON.
pub fn export_runtime_json(runtime: &FormRuntime) -> Result<String> {
    let map = runtime_to_json_map(runtime);
    Ok(serde_json::to_string_pretty(&JsonValue::Object(map))?)
}

/// Imports a JSON object payload directly into `runtime`.
pub fn import_runtime_json(runtime: &mut FormRuntime, json: &str) -> Result<BindReport> {
    let parsed: JsonValue = serde_json::from_str(json)?;
    let Some(obj) = parsed.as_object() else {
        return Err(Hwp2xError::InvalidFormat(
            "Form JSON payload must be a top-level JSON object".to_string(),
        ));
    };
    Ok(apply_json_map_to_runtime(runtime, obj))
}

/// Exports all `ClickHere` form fields in `doc` as pretty-printed JSON.
pub fn export_form_json(doc: &Document) -> Result<String> {
    let mut fields = BTreeMap::new();
    collect_document_click_here_map(doc, &mut fields);
    let mut obj = JsonMap::new();
    for (k, v) in fields {
        obj.insert(k, JsonValue::String(v));
    }
    Ok(serde_json::to_string_pretty(&JsonValue::Object(obj))?)
}

/// Imports a JSON object payload directly into matching `ClickHere` fields of `doc`.
pub fn import_form_json(doc: &mut Document, json: &str) -> Result<BindReport> {
    let parsed: JsonValue = serde_json::from_str(json)?;
    let Some(obj) = parsed.as_object() else {
        return Err(Hwp2xError::InvalidFormat(
            "Form JSON payload must be a top-level JSON object".to_string(),
        ));
    };
    let mut flat: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in obj {
        flat.insert(k.clone(), json_to_scalar_string(v));
    }
    Ok(apply_click_here_map_to_document(doc, &flat))
}

/// Exports all [`FormObject`](crate::model::FormObject) controls and `ClickHere` fields from
/// `lossless` as pretty-printed JSON.
pub fn export_lossless_form_json(lossless: &DocumentLossless) -> Result<String> {
    let runtime = FormRuntime::from_lossless(lossless);
    export_runtime_json(&runtime)
}

/// Imports a JSON object payload into all matching [`FormObject`](crate::model::FormObject) controls
/// (preserving radio-group mutual exclusion) and `ClickHere` fields of `lossless`.
pub fn import_lossless_form_json(
    lossless: &mut DocumentLossless,
    json: &str,
) -> Result<BindReport> {
    let mut runtime = FormRuntime::from_lossless(lossless);
    let report = import_runtime_json(&mut runtime, json)?;
    let _ = runtime.sync_to_lossless(lossless);
    Ok(report)
}

// ── Public XML / XFDF (ISO 19444) Export / Import API ──────────────────────

/// Serializes a deterministic map of `field_name -> Vec<value>` into standard ISO 19444 XFDF XML.
pub fn serialize_xfdf(fields: &BTreeMap<String, Vec<String>>) -> String {
    let mut out = String::with_capacity(256 + fields.len() * 64);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<xfdf xmlns=\"http://ns.adobe.com/xfdf/\" xml:space=\"preserve\">\n");
    out.push_str("  <fields>\n");
    for (name, values) in fields {
        out.push_str("    <field name=\"");
        push_xml_escaped(&mut out, name);
        out.push_str("\">\n");
        if values.is_empty() {
            out.push_str("      <value/>\n");
        } else {
            for val in values {
                out.push_str("      <value>");
                push_xml_escaped(&mut out, val);
                out.push_str("</value>\n");
            }
        }
        out.push_str("    </field>\n");
    }
    out.push_str("  </fields>\n");
    out.push_str("</xfdf>\n");
    out
}

/// Parses an ISO 19444 XFDF XML document into a deterministic `field_name -> Vec<value>` map.
///
/// Supports nested `<field name="parent"><field name="child">` dot-joined paths (`parent.child`),
/// multiple `<value>` elements per field (for multi-select `ListBox`), CDATA sections, and
/// full XML entity unescaping.
pub fn parse_xfdf(xfdf: &str) -> Result<BTreeMap<String, Vec<String>>> {
    let mut reader = Reader::from_str(xfdf);
    reader.config_mut().trim_text(false);

    let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut field_stack: Vec<String> = Vec::new();
    let mut in_value = false;
    let mut current_value = String::new();
    let mut saw_xfdf_or_fields = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = xml_local_name(e.name().as_ref());
                if tag.eq_ignore_ascii_case("xfdf") || tag.eq_ignore_ascii_case("fields") {
                    saw_xfdf_or_fields = true;
                } else if tag.eq_ignore_ascii_case("field") {
                    if let Some(name) = extract_xml_attr(&e, "name") {
                        field_stack.push(name);
                    }
                } else if tag.eq_ignore_ascii_case("value") && !field_stack.is_empty() {
                    in_value = true;
                    current_value.clear();
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = xml_local_name(e.name().as_ref());
                if tag.eq_ignore_ascii_case("xfdf") || tag.eq_ignore_ascii_case("fields") {
                    saw_xfdf_or_fields = true;
                } else if tag.eq_ignore_ascii_case("value") && !field_stack.is_empty() {
                    let full_name = field_stack.join(".");
                    fields.entry(full_name).or_default().push(String::new());
                } else if tag.eq_ignore_ascii_case("field")
                    && let Some(name) = extract_xml_attr(&e, "name")
                {
                    let mut path = field_stack.clone();
                    path.push(name);
                    fields.entry(path.join(".")).or_default();
                }
            }
            Ok(Event::Text(e)) => {
                if in_value {
                    let unescaped = e.unescape().map_err(|err| {
                        Hwp2xError::InvalidFormat(format!("XML entity decode error: {err}"))
                    })?;
                    current_value.push_str(&unescaped);
                }
            }
            Ok(Event::CData(e)) => {
                if in_value {
                    current_value.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::End(e)) => {
                let tag = xml_local_name(e.name().as_ref());
                if tag.eq_ignore_ascii_case("value") && in_value {
                    in_value = false;
                    if !field_stack.is_empty() {
                        let full_name = field_stack.join(".");
                        fields
                            .entry(full_name)
                            .or_default()
                            .push(std::mem::take(&mut current_value));
                    }
                } else if tag.eq_ignore_ascii_case("field") {
                    field_stack.pop();
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    if !saw_xfdf_or_fields && fields.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Input XML does not contain an <xfdf> or <fields> root element".to_string(),
        ));
    }

    Ok(fields)
}

/// Exports all form fields in `runtime` to ISO 19444 XFDF XML.
pub fn export_runtime_xfdf(runtime: &FormRuntime) -> Result<String> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut emitted_groups = BTreeSet::new();

    for field in runtime.fields() {
        match field.kind {
            FormControlKind::Button => {}
            FormControlKind::Edit | FormControlKind::ComboBox => {
                map.insert(field.id.clone(), vec![field.value.as_text()]);
            }
            FormControlKind::CheckBox => {
                let s = match field.value {
                    FormValue::Check(CheckState::Checked) => "Yes".to_string(),
                    FormValue::Check(CheckState::Indeterminate) => "Indeterminate".to_string(),
                    _ => "Off".to_string(),
                };
                map.insert(field.id.clone(), vec![s]);
            }
            FormControlKind::RadioButton => {
                if let Some(group) = &field.group_name {
                    if emitted_groups.insert(group.clone()) {
                        let s = runtime
                            .radio_group_value(group)
                            .unwrap_or_else(|| "Off".to_string());
                        map.insert(group.clone(), vec![s]);
                    }
                } else {
                    let s = if field.value.as_bool() {
                        field.radio_export_value.clone()
                    } else {
                        "Off".to_string()
                    };
                    map.insert(field.id.clone(), vec![s]);
                }
            }
            FormControlKind::ListBox => {
                map.insert(field.id.clone(), field.selected_items());
            }
            FormControlKind::ScrollBar => {
                map.insert(field.id.clone(), vec![field.value.as_text()]);
            }
        }
    }

    Ok(serialize_xfdf(&map))
}

/// Imports an ISO 19444 XFDF XML payload directly into `runtime`.
pub fn import_runtime_xfdf(runtime: &mut FormRuntime, xfdf: &str) -> Result<BindReport> {
    let parsed = parse_xfdf(xfdf)?;
    let mut json_map = JsonMap::new();
    for (k, vals) in parsed {
        let jval = match vals.len() {
            0 => JsonValue::String(String::new()),
            1 => {
                let single = &vals[0];
                if single.eq_ignore_ascii_case("Off")
                    && runtime.field(&k).is_some_and(|f| {
                        matches!(
                            f.kind,
                            FormControlKind::CheckBox | FormControlKind::RadioButton
                        )
                    })
                {
                    JsonValue::Bool(false)
                } else if single.eq_ignore_ascii_case("Off")
                    && !runtime.radio_group_members(&k).is_empty()
                {
                    JsonValue::Null
                } else {
                    JsonValue::String(single.clone())
                }
            }
            _ => JsonValue::Array(vals.into_iter().map(JsonValue::String).collect()),
        };
        json_map.insert(k, jval);
    }
    Ok(apply_json_map_to_runtime(runtime, &json_map))
}

/// Exports all `ClickHere` fields of `doc` as ISO 19444 XFDF XML.
pub fn export_xfdf(doc: &Document) -> Result<String> {
    let mut flat = BTreeMap::new();
    collect_document_click_here_map(doc, &mut flat);
    let multi: BTreeMap<String, Vec<String>> =
        flat.into_iter().map(|(k, v)| (k, vec![v])).collect();
    Ok(serialize_xfdf(&multi))
}

/// Imports an ISO 19444 XFDF XML payload directly into matching `ClickHere` fields of `doc`.
pub fn import_xfdf(doc: &mut Document, xfdf: &str) -> Result<BindReport> {
    let parsed = parse_xfdf(xfdf)?;
    let mut flat = BTreeMap::new();
    for (k, vals) in parsed {
        flat.insert(k, vals.join(", "));
    }
    Ok(apply_click_here_map_to_document(doc, &flat))
}

/// Exports all [`FormObject`](crate::model::FormObject) controls and `ClickHere` fields from
/// `lossless` as ISO 19444 XFDF XML.
pub fn export_lossless_xfdf(lossless: &DocumentLossless) -> Result<String> {
    let runtime = FormRuntime::from_lossless(lossless);
    export_runtime_xfdf(&runtime)
}

/// Imports an ISO 19444 XFDF XML payload into all matching [`FormObject`](crate::model::FormObject)
/// controls and `ClickHere` fields of `lossless`.
pub fn import_lossless_xfdf(lossless: &mut DocumentLossless, xfdf: &str) -> Result<BindReport> {
    let mut runtime = FormRuntime::from_lossless(lossless);
    let report = import_runtime_xfdf(&mut runtime, xfdf)?;
    let _ = runtime.sync_to_lossless(lossless);
    Ok(report)
}

// ── Document ClickHere Traversal Helpers ───────────────────────────────────

fn collect_document_click_here_map(doc: &Document, out: &mut BTreeMap<String, String>) {
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            collect_paragraph_click_here_map(para, out);
        }
        for hf in sec.headers.iter().chain(sec.footers.iter()) {
            for para in &hf.paragraphs {
                collect_paragraph_click_here_map(para, out);
            }
        }
    }
}

fn collect_paragraph_click_here_map(para: &Paragraph, out: &mut BTreeMap<String, String>) {
    for run in &para.runs {
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) if f.kind == FieldKind::ClickHere => {
                    if !f.name.is_empty() {
                        out.entry(f.name.clone()).or_insert_with(|| f.text.clone());
                    }
                }
                InlineControl::Table(tbl) => {
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            for p in &cell.paragraphs {
                                collect_paragraph_click_here_map(p, out);
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for p in &tb.paragraphs {
                        collect_paragraph_click_here_map(p, out);
                    }
                }
                InlineControl::Shape(sh) => {
                    for p in &sh.paragraphs {
                        collect_paragraph_click_here_map(p, out);
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    for p in &fn_obj.paragraphs {
                        collect_paragraph_click_here_map(p, out);
                    }
                }
                _ => {}
            }
        }
    }
}

fn apply_click_here_map_to_document(
    doc: &mut Document,
    data: &BTreeMap<String, String>,
) -> BindReport {
    let mut matched_keys = BTreeSet::new();
    let mut total_applied = 0usize;

    for sec in &mut doc.sections {
        for para in &mut sec.paragraphs {
            total_applied += apply_click_here_to_paragraph(para, data, &mut matched_keys);
        }
        for hf in sec.headers.iter_mut().chain(sec.footers.iter_mut()) {
            for para in &mut hf.paragraphs {
                total_applied += apply_click_here_to_paragraph(para, data, &mut matched_keys);
            }
        }
    }

    let missing_fields: Vec<String> = data
        .keys()
        .filter(|k| !matched_keys.contains(*k))
        .cloned()
        .collect();

    BindReport {
        updated_fields: matched_keys.into_iter().collect(),
        missing_fields,
        skipped_readonly: Vec::new(),
        total_applied,
    }
}

fn apply_click_here_to_paragraph(
    para: &mut Paragraph,
    data: &BTreeMap<String, String>,
    matched_keys: &mut BTreeSet<String>,
) -> usize {
    let mut count = 0usize;
    for run in &mut para.runs {
        if let Some(ctrl) = &mut run.control {
            match ctrl {
                InlineControl::Field(f) if f.kind == FieldKind::ClickHere => {
                    if let Some(val) = data.get(&f.name) {
                        f.text = val.clone();
                        matched_keys.insert(f.name.clone());
                        count += 1;
                    }
                }
                InlineControl::Table(tbl) => {
                    for row in &mut tbl.rows {
                        for cell in &mut row.cells {
                            for p in &mut cell.paragraphs {
                                count += apply_click_here_to_paragraph(p, data, matched_keys);
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for p in &mut tb.paragraphs {
                        count += apply_click_here_to_paragraph(p, data, matched_keys);
                    }
                }
                InlineControl::Shape(sh) => {
                    for p in &mut sh.paragraphs {
                        count += apply_click_here_to_paragraph(p, data, matched_keys);
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    for p in &mut fn_obj.paragraphs {
                        count += apply_click_here_to_paragraph(p, data, matched_keys);
                    }
                }
                _ => {}
            }
        }
    }
    count
}

// ── Conversion & XML Helpers ───────────────────────────────────────────────

fn json_to_scalar_string(val: &JsonValue) -> String {
    match val {
        JsonValue::Null => String::new(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::String(s) => s.clone(),
        JsonValue::Array(arr) => arr
            .iter()
            .map(json_to_scalar_string)
            .collect::<Vec<_>>()
            .join(", "),
        JsonValue::Object(_) => val.to_string(),
    }
}

fn json_to_string_list(val: &JsonValue) -> Vec<String> {
    match val {
        JsonValue::Array(arr) => arr.iter().map(json_to_scalar_string).collect(),
        JsonValue::String(s) => {
            if s.trim().is_empty() {
                Vec::new()
            } else {
                s.split(',').map(|p| p.trim().to_string()).collect()
            }
        }
        JsonValue::Null => Vec::new(),
        other => vec![json_to_scalar_string(other)],
    }
}

fn json_to_check_state(val: &JsonValue) -> CheckState {
    match val {
        JsonValue::Bool(true) => CheckState::Checked,
        JsonValue::Bool(false) | JsonValue::Null => CheckState::Unchecked,
        JsonValue::Number(n) => match n.as_i64() {
            Some(1) => CheckState::Checked,
            Some(2) => CheckState::Indeterminate,
            _ => CheckState::Unchecked,
        },
        JsonValue::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "y" | "on" | "checked" => CheckState::Checked,
            "indeterminate" | "2" => CheckState::Indeterminate,
            _ => CheckState::Unchecked,
        },
        _ => CheckState::Unchecked,
    }
}

fn json_to_i32(val: &JsonValue) -> Option<i32> {
    match val {
        JsonValue::Number(n) => n
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .or_else(|| n.as_f64().map(|f| f.round() as i32)),
        JsonValue::String(s) => s.trim().parse::<i32>().ok(),
        _ => None,
    }
}

fn push_xml_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
}

fn xml_local_name(raw: &[u8]) -> String {
    let s = std::str::from_utf8(raw).unwrap_or_default();
    match s.rsplit_once(':') {
        Some((_, local)) => local.to_string(),
        None => s.to_string(),
    }
}

fn extract_xml_attr(e: &quick_xml::events::BytesStart<'_>, attr_name: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if xml_local_name(attr.key.as_ref()).eq_ignore_ascii_case(attr_name)
            && let Ok(val) = attr.unescape_value()
        {
            return Some(val.into_owned());
        }
    }
    None
}
