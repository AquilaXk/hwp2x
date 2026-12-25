//! Interactive [`FormRuntime`] managing all 7 Hancom [`FormObject`] controls plus `ClickHere` fields,
//! mutually exclusive radio-button `group_name` coordination, tab-order focus navigation,
//! dirty-field tracking, reset-to-defaults, and a deterministic WASM-safe event log.

use crate::error::{Hwp2xError, Result};
use crate::model::{
    CheckState, Document, DocumentLossless, DrawingGeometry, FieldKind, FormControlKind,
    FormObject, InlineControl, Paragraph, RichFieldKind, RichInlineControl, RichShapeObject,
    ScrollBarOrientation,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Origin of a field managed by [`FormRuntime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FormFieldSource {
    #[default]
    FormObject,
    ClickHere,
}

/// Optional document anchor location for a registered form field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct FormFieldLocation {
    pub section: usize,
    pub paragraph: usize,
}

/// Typed runtime value stored for any Hancom form control or `ClickHere` field.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum FormValue {
    Text(String),
    Check(CheckState),
    Choice {
        selected_indices: Vec<usize>,
        text: String,
    },
    Scroll(i32),
    Button {
        clicks: u64,
    },
    #[default]
    None,
}

impl FormValue {
    /// Returns `true` when this value represents an unfilled/empty state.
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Text(s) => s.trim().is_empty(),
            Self::Check(state) => *state == CheckState::Unchecked,
            Self::Choice {
                selected_indices,
                text,
            } => selected_indices.is_empty() && text.trim().is_empty(),
            Self::Scroll(_) => false,
            Self::Button { clicks } => *clicks == 0,
            Self::None => true,
        }
    }

    /// Converts the runtime value to a canonical display/string representation.
    pub fn as_text(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Check(CheckState::Checked) => "true".to_string(),
            Self::Check(CheckState::Unchecked) => "false".to_string(),
            Self::Check(CheckState::Indeterminate) => "indeterminate".to_string(),
            Self::Choice { text, .. } => text.clone(),
            Self::Scroll(v) => v.to_string(),
            Self::Button { clicks } => clicks.to_string(),
            Self::None => String::new(),
        }
    }

    /// Interprets the value as a boolean flag.
    pub fn as_bool(&self) -> bool {
        match self {
            Self::Check(CheckState::Checked) => true,
            Self::Check(_) | Self::None => false,
            Self::Text(s) => matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "y" | "on" | "checked"
            ),
            Self::Choice {
                selected_indices,
                text,
            } => !selected_indices.is_empty() || !text.trim().is_empty(),
            Self::Scroll(v) => *v != 0,
            Self::Button { clicks } => *clicks > 0,
        }
    }

    /// Attempts to parse a finite numeric representation (stripping grouping commas & whitespace).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Scroll(v) => Some(f64::from(*v)),
            Self::Check(CheckState::Checked) => Some(1.0),
            Self::Check(CheckState::Unchecked) => Some(0.0),
            Self::Check(CheckState::Indeterminate) | Self::None => None,
            Self::Button { clicks } => Some(*clicks as f64),
            Self::Text(s) | Self::Choice { text: s, .. } => parse_numeric_str(s),
        }
    }
}

/// Parses a human-formatted numeric string (allowing thousands commas and surrounding whitespace).
pub(crate) fn parse_numeric_str(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: String = trimmed.chars().filter(|&c| c != ',' && c != '_').collect();
    let val = cleaned.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

/// Structured event kind emitted by [`FormRuntime`] interactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormEventKind {
    Focused,
    Blurred,
    ValueChanged {
        old: FormValue,
        new: FormValue,
    },
    RadioGroupChanged {
        group_name: String,
        selected_id: String,
        deselected_ids: Vec<String>,
    },
    ButtonPressed {
        click_count: u64,
    },
    Scrolled {
        old: i32,
        new: i32,
    },
    FieldReset,
    ResetAll,
    Calculated {
        formula: String,
        formatted: String,
    },
}

/// Deterministic, WASM-safe event log record (ordered by monotonic `seq`, zero `std::time`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormEvent {
    pub seq: u64,
    pub field_id: String,
    pub kind: FormEventKind,
}

/// Complete runtime state for a single interactive form control or `ClickHere` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormFieldState {
    pub id: String,
    pub kind: FormControlKind,
    pub source: FormFieldSource,
    pub caption: String,
    pub instruction: String,
    /// Radio-button mutual-exclusion group identifier (`groupName` / `group_name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    /// Export value emitted when a `RadioButton` is selected (falls back to caption or id).
    pub radio_export_value: String,
    pub tab_order: i32,
    pub tab_stop: bool,
    pub registration_index: usize,
    pub enabled: bool,
    pub read_only: bool,
    pub tri_state: bool,
    pub multi_select: bool,
    pub password: bool,
    pub multiline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_shape_id: Option<u16>,
    #[serde(default)]
    pub items: Vec<String>,
    pub scroll_orientation: ScrollBarOrientation,
    pub scroll_min: i32,
    pub scroll_max: i32,
    pub scroll_page_step: i32,
    pub value: FormValue,
    pub default_value: FormValue,
    pub dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<FormFieldLocation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, String>,
}

impl FormFieldState {
    /// Builds a [`FormFieldState`] from a Hancom [`FormObject`].
    pub fn from_form_object(
        id: String,
        form: &FormObject,
        registration_index: usize,
        location: Option<FormFieldLocation>,
    ) -> Self {
        let group_name = extract_group_name(form);
        let tab_order = extract_tab_order(form).unwrap_or(registration_index as i32);
        let tab_stop = extract_tab_stop(form).unwrap_or(true);
        let tri_state = extract_bool_prop(form, &["triState", "tri_state", "tristate"])
            .unwrap_or(form.check_state == CheckState::Indeterminate);
        let multi_select = extract_bool_prop(
            form,
            &["multiSelect", "multi_select", "multiselect", "listBoxMulti"],
        )
        .unwrap_or(form.selected_indices.len() > 1);

        let radio_export_value = if !form.value.trim().is_empty() {
            form.value.clone()
        } else if !form.caption.trim().is_empty() {
            form.caption.clone()
        } else {
            id.clone()
        };

        let (scroll_min, scroll_max) = if form.scroll_min <= form.scroll_max {
            (form.scroll_min, form.scroll_max)
        } else {
            (form.scroll_max, form.scroll_min)
        };

        let initial_value = match form.kind {
            FormControlKind::Button => FormValue::Button { clicks: 0 },
            FormControlKind::CheckBox | FormControlKind::RadioButton => {
                FormValue::Check(form.check_state)
            }
            FormControlKind::ComboBox => {
                let valid_indices: Vec<usize> = form
                    .selected_indices
                    .iter()
                    .copied()
                    .filter(|&i| i < form.items.len())
                    .take(1)
                    .collect();
                let text = valid_indices
                    .first()
                    .and_then(|&i| form.items.get(i))
                    .cloned()
                    .or_else(|| (!form.text.is_empty()).then(|| form.text.clone()))
                    .or_else(|| (!form.value.is_empty()).then(|| form.value.clone()))
                    .unwrap_or_default();
                let indices = if valid_indices.is_empty() && !text.is_empty() {
                    form.items
                        .iter()
                        .position(|item| item == &text)
                        .map(|i| vec![i])
                        .unwrap_or_default()
                } else {
                    valid_indices
                };
                FormValue::Choice {
                    selected_indices: indices,
                    text,
                }
            }
            FormControlKind::ListBox => {
                let mut indices: Vec<usize> = form
                    .selected_indices
                    .iter()
                    .copied()
                    .filter(|&i| i < form.items.len())
                    .collect();
                indices.sort_unstable();
                indices.dedup();
                if !multi_select && indices.len() > 1 {
                    indices.truncate(1);
                }
                let text = indices
                    .iter()
                    .filter_map(|&i| form.items.get(i).map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(", ");
                FormValue::Choice {
                    selected_indices: indices,
                    text,
                }
            }
            FormControlKind::Edit => {
                let text = if !form.text.is_empty() {
                    form.text.clone()
                } else {
                    form.value.clone()
                };
                FormValue::Text(text)
            }
            FormControlKind::ScrollBar => {
                FormValue::Scroll(form.scroll_value.clamp(scroll_min, scroll_max))
            }
        };

        Self {
            id,
            kind: form.kind,
            source: FormFieldSource::FormObject,
            caption: form.caption.clone(),
            instruction: String::new(),
            group_name,
            radio_export_value,
            tab_order,
            tab_stop,
            registration_index,
            enabled: form.enabled,
            read_only: form.read_only,
            tri_state,
            multi_select,
            password: form.password,
            multiline: form.multiline,
            char_shape_id: form.char_shape_id,
            items: form.items.clone(),
            scroll_orientation: form.scroll_orientation,
            scroll_min,
            scroll_max,
            scroll_page_step: form.scroll_page_step.max(1),
            default_value: initial_value.clone(),
            value: initial_value,
            dirty: false,
            location,
            properties: form.properties.clone(),
        }
    }

    /// Returns `true` if this control can receive keyboard focus during tab traversal.
    pub fn is_focusable(&self) -> bool {
        self.enabled && self.tab_stop
    }

    /// Returns the list of currently selected item strings for `ComboBox` / `ListBox`.
    pub fn selected_items(&self) -> Vec<String> {
        match &self.value {
            FormValue::Choice {
                selected_indices,
                text,
            } => {
                let items: Vec<String> = selected_indices
                    .iter()
                    .filter_map(|&i| self.items.get(i).cloned())
                    .collect();
                if items.is_empty() && !text.is_empty() {
                    vec![text.clone()]
                } else {
                    items
                }
            }
            _ => Vec::new(),
        }
    }

    /// Applies this runtime field's current state back onto a matching Hancom [`FormObject`].
    pub fn apply_to_form_object(&self, form: &mut FormObject) {
        match (&self.kind, &self.value) {
            (FormControlKind::CheckBox, FormValue::Check(st)) => {
                form.check_state = *st;
                form.value = match st {
                    CheckState::Checked => "1".to_string(),
                    CheckState::Unchecked => "0".to_string(),
                    CheckState::Indeterminate => "2".to_string(),
                };
            }
            (FormControlKind::RadioButton, FormValue::Check(st)) => {
                form.check_state = *st;
                if !self.radio_export_value.is_empty() {
                    form.value = self.radio_export_value.clone();
                }
            }
            (
                FormControlKind::ComboBox | FormControlKind::ListBox,
                FormValue::Choice {
                    selected_indices,
                    text,
                },
            ) => {
                form.selected_indices = selected_indices.clone();
                form.text = text.clone();
                form.value = text.clone();
            }
            (FormControlKind::Edit, FormValue::Text(t)) => {
                form.text = t.clone();
                form.value = t.clone();
            }
            (FormControlKind::ScrollBar, FormValue::Scroll(v)) => {
                let clamped = (*v).clamp(self.scroll_min, self.scroll_max);
                form.scroll_value = clamped;
                form.value = clamped.to_string();
            }
            (FormControlKind::Button, FormValue::Button { clicks }) => {
                form.value = clicks.to_string();
            }
            _ => {}
        }
    }
}

/// Interactive runtime state manager for Hancom `FormObject` controls and `ClickHere` fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FormRuntime {
    fields: BTreeMap<String, FormFieldState>,
    focused: Option<String>,
    events: Vec<FormEvent>,
    next_seq: u64,
    next_reg_idx: usize,
}

impl FormRuntime {
    /// Creates an empty [`FormRuntime`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`FormRuntime`] from all `ClickHere` fields discovered in `doc`.
    pub fn from_document(doc: &Document) -> Self {
        let mut rt = Self::new();
        rt.ingest_document_click_here(doc);
        rt
    }

    /// Builds a [`FormRuntime`] from all embedded [`FormObject`] controls in `lossless.paragraph_exts`
    /// (including nested [`ContainerShape`](crate::model::ContainerShape) groups) as well as all
    /// `ClickHere` fields in `lossless.document` and `lossless.paragraph_exts`.
    pub fn from_lossless(lossless: &DocumentLossless) -> Self {
        let mut rt = Self::new();

        // 1. Register all FormObject controls & RichFieldControl ClickHere fields from paragraph_exts.
        for (&(sec_idx, para_idx), ext) in &lossless.paragraph_exts {
            let loc = Some(FormFieldLocation {
                section: sec_idx,
                paragraph: para_idx,
            });
            for ctrl in &ext.rich_controls {
                match ctrl {
                    RichInlineControl::Shape(shape) => {
                        rt.ingest_shape_forms(shape, loc);
                    }
                    RichInlineControl::Field(rf)
                        if rf.kind == RichFieldKind::ClickHere
                            && !rf.name.is_empty()
                            && !rt.fields.contains_key(&rf.name) =>
                    {
                        rt.register_click_here(
                            rf.name.clone(),
                            rf.text.clone(),
                            rf.instruction.clone(),
                            loc,
                        );
                    }
                    _ => {}
                }
            }
            for fr in &ext.field_ranges {
                if fr.field.kind == RichFieldKind::ClickHere
                    && !fr.field.name.is_empty()
                    && !rt.fields.contains_key(&fr.field.name)
                {
                    rt.register_click_here(
                        fr.field.name.clone(),
                        fr.field.text.clone(),
                        fr.field.instruction.clone(),
                        loc,
                    );
                }
            }
        }

        // 2. Register any legacy ClickHere fields from Document.sections.
        rt.ingest_document_click_here(&lossless.document);

        // 3. Enforce initial radio-group invariant (at most one Checked per group).
        rt.normalize_radio_groups();

        rt
    }

    fn ingest_shape_forms(&mut self, shape: &RichShapeObject, loc: Option<FormFieldLocation>) {
        match &shape.geometry {
            DrawingGeometry::Form(form) => {
                self.register_form_object(form, loc);
            }
            DrawingGeometry::Container(container) => {
                for child in &container.children {
                    self.ingest_shape_forms(child, loc);
                }
            }
            _ => {}
        }
    }

    fn ingest_document_click_here(&mut self, doc: &Document) {
        for (sec_idx, sec) in doc.sections.iter().enumerate() {
            for (para_idx, para) in sec.paragraphs.iter().enumerate() {
                self.ingest_paragraph_click_here(
                    para,
                    Some(FormFieldLocation {
                        section: sec_idx,
                        paragraph: para_idx,
                    }),
                );
            }
            for hf in sec.headers.iter().chain(sec.footers.iter()) {
                for para in &hf.paragraphs {
                    self.ingest_paragraph_click_here(para, None);
                }
            }
        }
    }

    fn ingest_paragraph_click_here(
        &mut self,
        para: &Paragraph,
        location: Option<FormFieldLocation>,
    ) {
        for run in &para.runs {
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Field(f) if f.kind == FieldKind::ClickHere => {
                        if !f.name.is_empty() && !self.fields.contains_key(&f.name) {
                            let id = self.register_click_here(
                                f.name.clone(),
                                f.text.clone(),
                                f.instruction.clone(),
                                location,
                            );
                            if let Some(st) = self.fields.get_mut(&id) {
                                st.char_shape_id = Some(run.char_shape_id);
                            }
                        }
                    }
                    InlineControl::Table(tbl) => {
                        for row in &tbl.rows {
                            for cell in &row.cells {
                                for p in &cell.paragraphs {
                                    self.ingest_paragraph_click_here(p, location);
                                }
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        for p in &tb.paragraphs {
                            self.ingest_paragraph_click_here(p, location);
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for p in &sh.paragraphs {
                            self.ingest_paragraph_click_here(p, location);
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        for p in &fn_obj.paragraphs {
                            self.ingest_paragraph_click_here(p, location);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn normalize_radio_groups(&mut self) {
        let mut seen_checked_groups = BTreeSet::new();
        let ids: Vec<String> = self.fields.keys().cloned().collect();
        for id in ids {
            if let Some(field) = self.fields.get_mut(&id)
                && field.kind == FormControlKind::RadioButton
                && field.value == FormValue::Check(CheckState::Checked)
                && let Some(group) = &field.group_name
                && !seen_checked_groups.insert(group.clone())
            {
                field.value = FormValue::Check(CheckState::Unchecked);
                field.default_value = FormValue::Check(CheckState::Unchecked);
            }
        }
    }

    /// Registers a Hancom [`FormObject`] into this runtime and returns its assigned field ID.
    pub fn register_form_object(
        &mut self,
        form: &FormObject,
        location: Option<FormFieldLocation>,
    ) -> String {
        let reg_idx = self.next_reg_idx;
        self.next_reg_idx += 1;
        let base_id = if !form.name.trim().is_empty() {
            form.name.trim().to_string()
        } else {
            format!("{}_{}", form.kind.to_hwpx_tag(), reg_idx + 1)
        };
        let id = self.allocate_unique_id(&base_id);
        let state = FormFieldState::from_form_object(id.clone(), form, reg_idx, location);
        self.fields.insert(id.clone(), state);
        id
    }

    /// Registers a `ClickHere` field as an editable text field in this runtime.
    pub fn register_click_here(
        &mut self,
        name: impl Into<String>,
        text: impl Into<String>,
        instruction: impl Into<String>,
        location: Option<FormFieldLocation>,
    ) -> String {
        let reg_idx = self.next_reg_idx;
        self.next_reg_idx += 1;
        let raw_name = name.into();
        let base_id = if raw_name.trim().is_empty() {
            format!("click_here_{}", reg_idx + 1)
        } else {
            raw_name.trim().to_string()
        };
        let id = self.allocate_unique_id(&base_id);
        let val = FormValue::Text(text.into());
        let state = FormFieldState {
            id: id.clone(),
            kind: FormControlKind::Edit,
            source: FormFieldSource::ClickHere,
            caption: id.clone(),
            instruction: instruction.into(),
            group_name: None,
            radio_export_value: String::new(),
            tab_order: reg_idx as i32,
            tab_stop: true,
            registration_index: reg_idx,
            enabled: true,
            read_only: false,
            tri_state: false,
            multi_select: false,
            password: false,
            multiline: false,
            char_shape_id: None,
            items: Vec::new(),
            scroll_orientation: ScrollBarOrientation::Vertical,
            scroll_min: 0,
            scroll_max: 100,
            scroll_page_step: 10,
            default_value: val.clone(),
            value: val,
            dirty: false,
            location,
            properties: BTreeMap::new(),
        };
        self.fields.insert(id.clone(), state);
        id
    }

    /// Inserts a pre-configured [`FormFieldState`] directly.
    pub fn add_field(&mut self, mut field: FormFieldState) {
        let reg_idx = self.next_reg_idx;
        self.next_reg_idx += 1;
        field.registration_index = reg_idx;
        self.fields.insert(field.id.clone(), field);
    }

    fn allocate_unique_id(&self, base: &str) -> String {
        if !self.fields.contains_key(base) {
            return base.to_string();
        }
        let mut suffix = 2usize;
        loop {
            let candidate = format!("{base}_{suffix}");
            if !self.fields.contains_key(&candidate) {
                return candidate;
            }
            suffix += 1;
        }
    }

    /// Number of registered fields.
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Returns `true` when no fields are registered.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Looks up a field by ID.
    pub fn field(&self, field_id: &str) -> Option<&FormFieldState> {
        self.fields.get(field_id)
    }

    /// Mutably looks up a field by ID.
    pub fn field_mut(&mut self, field_id: &str) -> Option<&mut FormFieldState> {
        self.fields.get_mut(field_id)
    }

    /// Iterates over all fields ordered deterministically by field ID.
    pub fn fields(&self) -> impl Iterator<Item = &FormFieldState> {
        self.fields.values()
    }

    /// Returns all field IDs in deterministic registration order.
    pub fn field_ids_in_registration_order(&self) -> Vec<String> {
        let mut pairs: Vec<(usize, &str)> = self
            .fields
            .values()
            .map(|f| (f.registration_index, f.id.as_str()))
            .collect();
        pairs.sort_by_key(|&(idx, _)| idx);
        pairs.into_iter().map(|(_, id)| id.to_string()).collect()
    }

    /// Returns the current typed [`FormValue`] for `field_id`.
    pub fn get_value(&self, field_id: &str) -> Option<&FormValue> {
        self.fields.get(field_id).map(|f| &f.value)
    }

    /// Returns the canonical string value for `field_id` (including radio-group lookup by `group_name`!).
    pub fn get_text_value(&self, field_id: &str) -> Option<String> {
        if let Some(f) = self.fields.get(field_id) {
            return Some(match (&f.kind, &f.value) {
                (FormControlKind::RadioButton, FormValue::Check(CheckState::Checked)) => {
                    f.radio_export_value.clone()
                }
                (FormControlKind::RadioButton, _) => String::new(),
                _ => f.value.as_text(),
            });
        }
        // Fallback: allow querying a radio group directly by its `group_name`!
        self.radio_group_value(field_id)
    }

    /// Returns a parsed numeric value for `field_id`, if parseable as finite `f64`.
    pub fn get_numeric_value(&self, field_id: &str) -> Option<f64> {
        if let Some(f) = self.fields.get(field_id) {
            return f.value.as_f64();
        }
        self.radio_group_value(field_id)
            .and_then(|s| parse_numeric_str(&s))
    }

    // ── Event Log ──────────────────────────────────────────────────────────

    fn push_event(&mut self, field_id: impl Into<String>, kind: FormEventKind) {
        self.next_seq += 1;
        self.events.push(FormEvent {
            seq: self.next_seq,
            field_id: field_id.into(),
            kind,
        });
    }

    /// Immutable slice of all logged form events.
    pub fn events(&self) -> &[FormEvent] {
        &self.events
    }

    /// Drains and returns all logged events since the last drain.
    pub fn drain_events(&mut self) -> Vec<FormEvent> {
        std::mem::take(&mut self.events)
    }

    /// Clears the event log without resetting the monotonic sequence counter.
    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    // ── Tab-Order Focus Navigation ─────────────────────────────────────────

    /// Returns focusable field IDs sorted by `(tab_order, registration_index)`.
    pub fn tab_order_ids(&self) -> Vec<String> {
        let mut focusable: Vec<(i32, usize, &str)> = self
            .fields
            .values()
            .filter(|f| f.is_focusable())
            .map(|f| (f.tab_order, f.registration_index, f.id.as_str()))
            .collect();
        focusable.sort_by_key(|&(tab, reg, _)| (tab, reg));
        focusable
            .into_iter()
            .map(|(_, _, id)| id.to_string())
            .collect()
    }

    /// Returns the currently focused field ID, if any.
    pub fn focused_field(&self) -> Option<&str> {
        self.focused.as_deref()
    }

    /// Moves focus directly to `field_id` (must exist and be focusable).
    pub fn focus(&mut self, field_id: &str) -> Result<()> {
        let field = self
            .fields
            .get(field_id)
            .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Unknown form field '{field_id}'")))?;
        if !field.is_focusable() {
            return Err(Hwp2xError::Command(format!(
                "Form field '{field_id}' is not focusable (enabled={}, tab_stop={})",
                field.enabled, field.tab_stop
            )));
        }
        if self.focused.as_deref() == Some(field_id) {
            return Ok(());
        }
        if let Some(prev) = self.focused.take() {
            self.push_event(prev, FormEventKind::Blurred);
        }
        self.focused = Some(field_id.to_string());
        self.push_event(field_id, FormEventKind::Focused);
        Ok(())
    }

    /// Clears focus from the currently focused field, emitting a [`FormEventKind::Blurred`] event.
    pub fn blur(&mut self) {
        if let Some(prev) = self.focused.take() {
            self.push_event(prev, FormEventKind::Blurred);
        }
    }

    /// Advances keyboard focus to the next focusable field in tab order (wrapping cleanly).
    pub fn next_field(&mut self) -> Option<String> {
        let order = self.tab_order_ids();
        if order.is_empty() {
            self.blur();
            return None;
        }
        let target = match &self.focused {
            Some(cur) => match order.iter().position(|id| id == cur) {
                Some(idx) => order[(idx + 1) % order.len()].clone(),
                None => order[0].clone(),
            },
            None => order[0].clone(),
        };
        let _ = self.focus(&target);
        Some(target)
    }

    /// Moves keyboard focus to the previous focusable field in tab order (wrapping cleanly).
    pub fn prev_field(&mut self) -> Option<String> {
        let order = self.tab_order_ids();
        if order.is_empty() {
            self.blur();
            return None;
        }
        let target = match &self.focused {
            Some(cur) => match order.iter().position(|id| id == cur) {
                Some(idx) => order[(idx + order.len() - 1) % order.len()].clone(),
                None => order[order.len() - 1].clone(),
            },
            None => order[order.len() - 1].clone(),
        };
        let _ = self.focus(&target);
        Some(target)
    }

    // ── Control Operations (All 7 Hancom FormControlKinds) ─────────────────

    fn ensure_mutable(&self, field_id: &str) -> Result<&FormFieldState> {
        let field = self
            .fields
            .get(field_id)
            .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Unknown form field '{field_id}'")))?;
        if !field.enabled {
            return Err(Hwp2xError::Command(format!(
                "Form field '{field_id}' is disabled"
            )));
        }
        if field.read_only {
            return Err(Hwp2xError::Command(format!(
                "Form field '{field_id}' is read-only"
            )));
        }
        Ok(field)
    }

    fn get_field_mut(&mut self, field_id: &str) -> Result<&mut FormFieldState> {
        self.fields
            .get_mut(field_id)
            .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Form field '{field_id}' not found")))
    }

    /// 1. `Button`: Triggers a button press, incrementing its click count and logging `ButtonPressed`.
    pub fn press_button(&mut self, field_id: &str) -> Result<u64> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::Button {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected Button",
                field.kind
            )));
        }
        let f = self.get_field_mut(field_id)?;
        let next_clicks = match f.value {
            FormValue::Button { clicks } => clicks.saturating_add(1),
            _ => 1,
        };
        let old = f.value.clone();
        let new_val = FormValue::Button {
            clicks: next_clicks,
        };
        f.value = new_val.clone();
        f.dirty = f.value != f.default_value;
        self.push_event(
            field_id,
            FormEventKind::ButtonPressed {
                click_count: next_clicks,
            },
        );
        self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
        Ok(next_clicks)
    }

    /// 2 & 3. `CheckBox` / `RadioButton`: Sets tri-state check status.
    ///
    /// When checking a `RadioButton` belonging to a `group_name`, all sibling radio buttons in that
    /// group are automatically unchecked (mutually exclusive coordination).
    pub fn set_checked(&mut self, field_id: &str, state: CheckState) -> Result<()> {
        let field = self.ensure_mutable(field_id)?;
        match field.kind {
            FormControlKind::CheckBox => {
                let effective_state = if state == CheckState::Indeterminate && !field.tri_state {
                    CheckState::Checked
                } else {
                    state
                };
                let f = self.get_field_mut(field_id)?;
                let old = f.value.clone();
                let new_val = FormValue::Check(effective_state);
                if old == new_val {
                    return Ok(());
                }
                f.value = new_val.clone();
                f.dirty = f.value != f.default_value;
                self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
                Ok(())
            }
            FormControlKind::RadioButton => {
                if state == CheckState::Checked {
                    let _ = self.select_radio(field_id)?;
                    Ok(())
                } else {
                    let f = self.get_field_mut(field_id)?;
                    let old = f.value.clone();
                    let new_val = FormValue::Check(CheckState::Unchecked);
                    if old == new_val {
                        return Ok(());
                    }
                    f.value = new_val.clone();
                    f.dirty = f.value != f.default_value;
                    self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
                    Ok(())
                }
            }
            other => Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {other:?}, expected CheckBox or RadioButton"
            ))),
        }
    }

    /// 2. `CheckBox`: Toggles a checkbox (2-state `Unchecked <-> Checked`, or 3-state cycle when `tri_state`).
    pub fn toggle_checkbox(&mut self, field_id: &str) -> Result<CheckState> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::CheckBox {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected CheckBox",
                field.kind
            )));
        }
        let current = match field.value {
            FormValue::Check(st) => st,
            _ => CheckState::Unchecked,
        };
        let next = if field.tri_state {
            match current {
                CheckState::Unchecked => CheckState::Checked,
                CheckState::Checked => CheckState::Indeterminate,
                CheckState::Indeterminate => CheckState::Unchecked,
            }
        } else {
            match current {
                CheckState::Checked => CheckState::Unchecked,
                CheckState::Unchecked | CheckState::Indeterminate => CheckState::Checked,
            }
        };
        self.set_checked(field_id, next)?;
        Ok(next)
    }

    /// 3. `RadioButton`: Selects `field_id` and mutually excludes (unchecks) all sibling radio buttons
    ///    sharing the same `group_name`. Returns the list of sibling field IDs that were deselected.
    pub fn select_radio(&mut self, field_id: &str) -> Result<Vec<String>> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::RadioButton {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected RadioButton",
                field.kind
            )));
        }
        let group_name = field.group_name.clone();

        let mut deselected = Vec::new();
        if let Some(group) = &group_name {
            let siblings: Vec<String> = self
                .fields
                .values()
                .filter(|f| {
                    f.id != field_id
                        && f.kind == FormControlKind::RadioButton
                        && f.group_name.as_deref() == Some(group.as_str())
                        && f.value != FormValue::Check(CheckState::Unchecked)
                })
                .map(|f| f.id.clone())
                .collect();

            for sib_id in siblings {
                if let Some(sib) = self.fields.get_mut(&sib_id) {
                    let old = sib.value.clone();
                    let new_val = FormValue::Check(CheckState::Unchecked);
                    sib.value = new_val.clone();
                    sib.dirty = sib.value != sib.default_value;
                    deselected.push(sib_id.clone());
                    self.push_event(sib_id, FormEventKind::ValueChanged { old, new: new_val });
                }
            }
        }

        let f = self.get_field_mut(field_id)?;
        let old = f.value.clone();
        let new_val = FormValue::Check(CheckState::Checked);
        let changed = old != new_val;
        if changed {
            f.value = new_val.clone();
            f.dirty = f.value != f.default_value;
            self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
        }

        if let Some(group) = group_name
            && (changed || !deselected.is_empty())
        {
            self.push_event(
                field_id,
                FormEventKind::RadioGroupChanged {
                    group_name: group,
                    selected_id: field_id.to_string(),
                    deselected_ids: deselected.clone(),
                },
            );
        }

        Ok(deselected)
    }

    /// Returns all `RadioButton` fields belonging to `group_name` in registration order.
    pub fn radio_group_members(&self, group_name: &str) -> Vec<&FormFieldState> {
        let mut members: Vec<&FormFieldState> = self
            .fields
            .values()
            .filter(|f| {
                f.kind == FormControlKind::RadioButton
                    && f.group_name.as_deref() == Some(group_name)
            })
            .collect();
        members.sort_by_key(|f| f.registration_index);
        members
    }

    /// Returns the field ID of the currently checked `RadioButton` in `group_name`, if any.
    pub fn radio_group_selected(&self, group_name: &str) -> Option<&str> {
        self.fields
            .values()
            .find(|f| {
                f.kind == FormControlKind::RadioButton
                    && f.group_name.as_deref() == Some(group_name)
                    && f.value == FormValue::Check(CheckState::Checked)
            })
            .map(|f| f.id.as_str())
    }

    /// Returns the export value of the currently checked `RadioButton` in `group_name`, if any.
    pub fn radio_group_value(&self, group_name: &str) -> Option<String> {
        let id = self.radio_group_selected(group_name)?;
        self.fields.get(id).map(|f| f.radio_export_value.clone())
    }

    /// Selects a `RadioButton` inside `group_name` by matching its export value, caption, or field ID.
    pub fn select_radio_by_value(&mut self, group_name: &str, value: &str) -> Result<String> {
        let target_id = self
            .fields
            .values()
            .find(|f| {
                f.kind == FormControlKind::RadioButton
                    && f.group_name.as_deref() == Some(group_name)
                    && (f.radio_export_value == value || f.caption == value || f.id == value)
            })
            .map(|f| f.id.clone())
            .ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!(
                    "No radio button in group '{group_name}' matching value '{value}'"
                ))
            })?;
        let _ = self.select_radio(&target_id)?;
        Ok(target_id)
    }

    /// 4. `ComboBox`: Selects an item by 0-based index.
    pub fn select_combo_index(&mut self, field_id: &str, index: usize) -> Result<String> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::ComboBox {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected ComboBox",
                field.kind
            )));
        }
        let selected_text = field.items.get(index).cloned().ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!(
                "ComboBox '{field_id}' index {index} out of bounds (len={})",
                field.items.len()
            ))
        })?;
        let f = self.get_field_mut(field_id)?;
        let old = f.value.clone();
        let new_val = FormValue::Choice {
            selected_indices: vec![index],
            text: selected_text.clone(),
        };
        if old != new_val {
            f.value = new_val.clone();
            f.dirty = f.value != f.default_value;
            self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
        }
        Ok(selected_text)
    }

    /// 4. `ComboBox`: Sets free-form or item-matching text on a combo box.
    pub fn set_combo_text(&mut self, field_id: &str, text: impl Into<String>) -> Result<()> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::ComboBox {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected ComboBox",
                field.kind
            )));
        }
        let text = text.into();
        let matched_idx = field.items.iter().position(|item| item == &text);
        let f = self.get_field_mut(field_id)?;
        let old = f.value.clone();
        let new_val = FormValue::Choice {
            selected_indices: matched_idx.into_iter().collect(),
            text,
        };
        if old != new_val {
            f.value = new_val.clone();
            f.dirty = f.value != f.default_value;
            self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
        }
        Ok(())
    }

    /// 5. `ListBox`: Sets selected item indices (enforces single-select when `!multi_select`).
    pub fn select_list_indices(&mut self, field_id: &str, mut indices: Vec<usize>) -> Result<()> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::ListBox {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected ListBox",
                field.kind
            )));
        }
        for &idx in &indices {
            if idx >= field.items.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "ListBox '{field_id}' index {idx} out of bounds (len={})",
                    field.items.len()
                )));
            }
        }
        indices.sort_unstable();
        indices.dedup();
        if !field.multi_select && indices.len() > 1 {
            indices.truncate(1);
        }
        let joined = indices
            .iter()
            .filter_map(|&i| field.items.get(i).map(String::as_str))
            .collect::<Vec<_>>()
            .join(", ");
        let f = self.get_field_mut(field_id)?;
        let old = f.value.clone();
        let new_val = FormValue::Choice {
            selected_indices: indices,
            text: joined,
        };
        if old != new_val {
            f.value = new_val.clone();
            f.dirty = f.value != f.default_value;
            self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
        }
        Ok(())
    }

    /// 5. `ListBox`: Toggles selection of a single item index and returns the updated selected indices.
    pub fn toggle_list_index(&mut self, field_id: &str, index: usize) -> Result<Vec<usize>> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::ListBox {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected ListBox",
                field.kind
            )));
        }
        if index >= field.items.len() {
            return Err(Hwp2xError::InvalidIndex(format!(
                "ListBox '{field_id}' index {index} out of bounds (len={})",
                field.items.len()
            )));
        }
        let mut current = match &field.value {
            FormValue::Choice {
                selected_indices, ..
            } => selected_indices.clone(),
            _ => Vec::new(),
        };
        if let Some(pos) = current.iter().position(|&i| i == index) {
            current.remove(pos);
        } else if field.multi_select {
            current.push(index);
        } else {
            current = vec![index];
        }
        self.select_list_indices(field_id, current.clone())?;
        current.sort_unstable();
        current.dedup();
        Ok(current)
    }

    /// 6. `Edit` (and `ComboBox` / `ClickHere`): Sets text content (honoring `multiline` sanitization).
    pub fn set_text(&mut self, field_id: &str, text: impl Into<String>) -> Result<()> {
        let field = self.ensure_mutable(field_id)?;
        let kind = field.kind;
        let multiline = field.multiline;
        let raw = text.into();
        match kind {
            FormControlKind::Edit => {
                let normalized = if multiline {
                    raw
                } else {
                    raw.replace(['\r', '\n'], " ")
                };
                let f = self.get_field_mut(field_id)?;
                let old = f.value.clone();
                let new_val = FormValue::Text(normalized);
                if old != new_val {
                    f.value = new_val.clone();
                    f.dirty = f.value != f.default_value;
                    self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
                }
                Ok(())
            }
            FormControlKind::ComboBox => self.set_combo_text(field_id, raw),
            FormControlKind::ListBox => {
                let parts: Vec<&str> = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let indices: Vec<usize> = parts
                    .iter()
                    .filter_map(|part| field.items.iter().position(|it| it == part))
                    .collect();
                self.select_list_indices(field_id, indices)
            }
            FormControlKind::CheckBox => {
                let state = match raw.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "checked" | "on" => CheckState::Checked,
                    "indeterminate" | "2" => CheckState::Indeterminate,
                    _ => CheckState::Unchecked,
                };
                self.set_checked(field_id, state)
            }
            FormControlKind::RadioButton => {
                let is_on = matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes" | "checked" | "on"
                ) || raw == field.radio_export_value;
                self.set_checked(
                    field_id,
                    if is_on {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
            }
            FormControlKind::ScrollBar => {
                let parsed = raw.trim().parse::<i32>().map_err(|_| {
                    Hwp2xError::Command(format!(
                        "ScrollBar '{field_id}' expects an integer value, got '{raw}'"
                    ))
                })?;
                let _ = self.set_scroll(field_id, parsed)?;
                Ok(())
            }
            FormControlKind::Button => Err(Hwp2xError::Command(format!(
                "Cannot set text on Button '{field_id}'; use press_button()"
            ))),
        }
    }

    /// 7. `ScrollBar`: Sets scrollbar position clamped to `[scroll_min, scroll_max]`.
    pub fn set_scroll(&mut self, field_id: &str, value: i32) -> Result<i32> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::ScrollBar {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected ScrollBar",
                field.kind
            )));
        }
        let clamped = value.clamp(field.scroll_min, field.scroll_max);
        let f = self.get_field_mut(field_id)?;
        let old_val = f.value.clone();
        let old_num = match old_val {
            FormValue::Scroll(v) => v,
            _ => f.scroll_min,
        };
        let new_val = FormValue::Scroll(clamped);
        if old_val != new_val {
            f.value = new_val.clone();
            f.dirty = f.value != f.default_value;
            self.push_event(
                field_id,
                FormEventKind::Scrolled {
                    old: old_num,
                    new: clamped,
                },
            );
            self.push_event(
                field_id,
                FormEventKind::ValueChanged {
                    old: old_val,
                    new: new_val,
                },
            );
        }
        Ok(clamped)
    }

    /// 7. `ScrollBar`: Steps the scrollbar by `pages * scroll_page_step`, clamped to `[scroll_min, scroll_max]`.
    pub fn scroll_by_page(&mut self, field_id: &str, pages: i32) -> Result<i32> {
        let field = self.ensure_mutable(field_id)?;
        if field.kind != FormControlKind::ScrollBar {
            return Err(Hwp2xError::Command(format!(
                "Field '{field_id}' is {:?}, expected ScrollBar",
                field.kind
            )));
        }
        let cur = match field.value {
            FormValue::Scroll(v) => v,
            _ => field.scroll_min,
        };
        let delta = pages.saturating_mul(field.scroll_page_step);
        self.set_scroll(field_id, cur.saturating_add(delta))
    }

    /// Unified setter dispatching a typed [`FormValue`] according to the target control's semantics.
    pub fn set_value(&mut self, field_id: &str, value: FormValue) -> Result<()> {
        match value {
            FormValue::Text(s) => self.set_text(field_id, s),
            FormValue::Check(st) => self.set_checked(field_id, st),
            FormValue::Choice {
                selected_indices,
                text,
            } => {
                let kind = self.fields.get(field_id).map(|f| f.kind).ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("Unknown form field '{field_id}'"))
                })?;
                match kind {
                    FormControlKind::ComboBox => {
                        if let Some(&idx) = selected_indices.first() {
                            let _ = self.select_combo_index(field_id, idx)?;
                            Ok(())
                        } else {
                            self.set_combo_text(field_id, text)
                        }
                    }
                    FormControlKind::ListBox => {
                        self.select_list_indices(field_id, selected_indices)
                    }
                    _ => self.set_text(field_id, text),
                }
            }
            FormValue::Scroll(v) => {
                let _ = self.set_scroll(field_id, v)?;
                Ok(())
            }
            FormValue::Button { .. } => {
                let _ = self.press_button(field_id)?;
                Ok(())
            }
            FormValue::None => self.reset_field(field_id),
        }
    }

    /// Writes a calculated DAG value into `field_id` (allowed even on `read_only` target fields),
    /// emitting [`FormEventKind::Calculated`] and [`FormEventKind::ValueChanged`].
    pub fn set_calculated_value(
        &mut self,
        field_id: &str,
        formula: &str,
        formatted: String,
    ) -> Result<()> {
        let f = self
            .fields
            .get_mut(field_id)
            .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Unknown form field '{field_id}'")))?;
        let old = f.value.clone();
        let new_val = match f.kind {
            FormControlKind::ScrollBar => {
                let parsed = parse_numeric_str(&formatted).unwrap_or(0.0).round() as i32;
                FormValue::Scroll(parsed.clamp(f.scroll_min, f.scroll_max))
            }
            FormControlKind::ComboBox => {
                let idx = f.items.iter().position(|it| it == &formatted);
                FormValue::Choice {
                    selected_indices: idx.into_iter().collect(),
                    text: formatted.clone(),
                }
            }
            _ => FormValue::Text(formatted.clone()),
        };
        let changed = old != new_val;
        f.value = new_val.clone();
        f.dirty = f.value != f.default_value;
        self.push_event(
            field_id,
            FormEventKind::Calculated {
                formula: formula.to_string(),
                formatted,
            },
        );
        if changed {
            self.push_event(field_id, FormEventKind::ValueChanged { old, new: new_val });
        }
        Ok(())
    }

    // ── Dirty-Field Tracking & Reset-to-Defaults ───────────────────────────

    /// Returns `true` if any field differs from its default/clean state.
    pub fn is_dirty(&self) -> bool {
        self.fields.values().any(|f| f.dirty)
    }

    /// Returns `true` if `field_id` is currently marked dirty.
    pub fn is_field_dirty(&self, field_id: &str) -> bool {
        self.fields.get(field_id).is_some_and(|f| f.dirty)
    }

    /// Returns all dirty field IDs in deterministic sorted order.
    pub fn dirty_fields(&self) -> Vec<String> {
        self.fields
            .values()
            .filter(|f| f.dirty)
            .map(|f| f.id.clone())
            .collect()
    }

    /// Marks all fields clean (retaining their current values without modifying `default_value`).
    pub fn mark_clean(&mut self) {
        for f in self.fields.values_mut() {
            f.dirty = false;
        }
    }

    /// Promotes current field values to become the new defaults and clears dirty flags.
    pub fn commit_as_defaults(&mut self) {
        for f in self.fields.values_mut() {
            f.default_value = f.value.clone();
            f.dirty = false;
        }
    }

    /// Resets a single field back to its `default_value` and clears its dirty flag.
    pub fn reset_field(&mut self, field_id: &str) -> Result<()> {
        let f = self
            .fields
            .get_mut(field_id)
            .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Unknown form field '{field_id}'")))?;
        let old = f.value.clone();
        let def = f.default_value.clone();
        f.value = def.clone();
        f.dirty = false;
        self.push_event(field_id, FormEventKind::FieldReset);
        if old != def {
            self.push_event(field_id, FormEventKind::ValueChanged { old, new: def });
        }
        Ok(())
    }

    /// Resets every field in the runtime back to its `default_value` and clears all dirty flags.
    pub fn reset_all(&mut self) {
        for f in self.fields.values_mut() {
            f.value = f.default_value.clone();
            f.dirty = false;
        }
        self.push_event("*", FormEventKind::ResetAll);
    }

    // ── Sync Back to Document / DocumentLossless ───────────────────────────

    /// Writes current runtime values back into matching `ClickHere` fields of `doc`.
    /// Returns the number of document fields updated.
    pub fn sync_to_document(&self, doc: &mut Document) -> usize {
        let mut updated = 0usize;
        for sec in &mut doc.sections {
            for para in &mut sec.paragraphs {
                updated += self.sync_paragraph_click_here(para);
            }
            for hf in sec.headers.iter_mut().chain(sec.footers.iter_mut()) {
                for para in &mut hf.paragraphs {
                    updated += self.sync_paragraph_click_here(para);
                }
            }
        }
        updated
    }

    fn sync_paragraph_click_here(&self, para: &mut Paragraph) -> usize {
        let mut updated = 0usize;
        for run in &mut para.runs {
            if let Some(ctrl) = &mut run.control {
                match ctrl {
                    InlineControl::Field(f) if f.kind == FieldKind::ClickHere => {
                        if let Some(val) = self.get_text_value(&f.name) {
                            f.text = val;
                            updated += 1;
                        }
                    }
                    InlineControl::Table(tbl) => {
                        for row in &mut tbl.rows {
                            for cell in &mut row.cells {
                                for p in &mut cell.paragraphs {
                                    updated += self.sync_paragraph_click_here(p);
                                }
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        for p in &mut tb.paragraphs {
                            updated += self.sync_paragraph_click_here(p);
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for p in &mut sh.paragraphs {
                            updated += self.sync_paragraph_click_here(p);
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        for p in &mut fn_obj.paragraphs {
                            updated += self.sync_paragraph_click_here(p);
                        }
                    }
                    _ => {}
                }
            }
        }
        updated
    }

    /// Writes current runtime values back into all matching [`FormObject`] controls and `ClickHere`
    /// fields of `lossless`. Returns the total number of controls/fields updated.
    pub fn sync_to_lossless(&self, lossless: &mut DocumentLossless) -> usize {
        let mut updated = self.sync_to_document(&mut lossless.document);
        for ext in lossless.paragraph_exts.values_mut() {
            for ctrl in &mut ext.rich_controls {
                match ctrl {
                    RichInlineControl::Shape(shape) => {
                        updated += self.sync_shape_forms(shape);
                    }
                    RichInlineControl::Field(rf) if rf.kind == RichFieldKind::ClickHere => {
                        if let Some(val) = self.get_text_value(&rf.name) {
                            rf.dirty = !val.is_empty();
                            rf.text = val;
                            updated += 1;
                        }
                    }
                    _ => {}
                }
            }
            for fr in &mut ext.field_ranges {
                if fr.field.kind == RichFieldKind::ClickHere
                    && let Some(val) = self.get_text_value(&fr.field.name)
                {
                    fr.field.dirty = !val.is_empty();
                    fr.field.text = val;
                    updated += 1;
                }
            }
        }
        updated
    }

    fn sync_shape_forms(&self, shape: &mut RichShapeObject) -> usize {
        match &mut shape.geometry {
            DrawingGeometry::Form(form) => {
                if let Some(state) = self.fields.get(form.name.trim()) {
                    state.apply_to_form_object(form);
                    1
                } else {
                    0
                }
            }
            DrawingGeometry::Container(container) => {
                let mut count = 0usize;
                for child in &mut container.children {
                    count += self.sync_shape_forms(child);
                }
                count
            }
            _ => 0,
        }
    }
}

// ── Property Extraction Helpers ────────────────────────────────────────────

/// Extracts `group_name` for a `RadioButton` (or any grouped control) from [`FormObject::properties`].
pub fn extract_group_name(form: &FormObject) -> Option<String> {
    for key in ["groupName", "group_name", "group", "radioGroupName"] {
        if let Some(val) = find_prop_ci(&form.properties, key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Extracts explicit integer tab order from [`FormObject::properties`].
pub fn extract_tab_order(form: &FormObject) -> Option<i32> {
    for key in ["tabOrder", "tab_order", "tabIndex", "tab_index"] {
        if let Some(val) = find_prop_ci(&form.properties, key)
            && let Ok(parsed) = val.trim().parse::<i32>()
        {
            return Some(parsed);
        }
    }
    None
}

fn extract_tab_stop(form: &FormObject) -> Option<bool> {
    extract_bool_prop(form, &["tabStop", "tab_stop"])
}

fn extract_bool_prop(form: &FormObject, keys: &[&str]) -> Option<bool> {
    for key in keys {
        if let Some(val) = find_prop_ci(&form.properties, key) {
            return Some(matches!(
                val.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            ));
        }
    }
    None
}

fn find_prop_ci<'a>(props: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if let Some(v) = props.get(key) {
        return Some(v.as_str());
    }
    props
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}
